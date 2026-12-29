#!/usr/bin/env bash
# Runs every test suite in the repo and prints one total, summed with awk.
# Usage: tools/test-all.sh [log-dir] [suite...]   (default log dir: ./test-logs under the repo root)
# Set ARMILLARY_OFFLINE=1 to run cargo without network access (crates must already be cached).
# Suites: crates (the Rust workspace, crates/*), app (the Tauri app crate, app/src-tauri, its own
# workspace), web (typecheck and vitest in app, design and every package in ui/) and release (the release script).
# Without a suite all four run, one after the other. CI runs them on machines of their own, and the app
# suite in two parts (ARMILLARY_APP_PART=1/2 and 2/2).
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LOG="${1:-$ROOT/test-logs}"
[ $# -gt 0 ] && shift
[ $# -gt 0 ] || set -- crates app web release
SUITES=" $* "
for s in "$@"; do
  case "$s" in crates|app|web|release) ;; *) echo "unknown suite: $s (use crates, app, web or release)" >&2; exit 2 ;; esac
done
wants() { case "$SUITES" in *" $1 "*) return 0 ;; *) return 1 ;; esac; }
OFFLINE_FLAG=""; [ "${ARMILLARY_OFFLINE:-0}" = 1 ] && OFFLINE_FLAG="--offline"
mkdir -p "$LOG"
LOG="$(cd "$LOG" && pwd)"
rm -f "$LOG"/cargo-workspace.txt "$LOG"/cargo-app.txt "$LOG"/vitest-*.txt "$LOG"/typecheck-*.txt "$LOG/build-release.txt"
status=0

if wants crates; then
  (cd "$ROOT" && cargo test ${OFFLINE_FLAG:+$OFFLINE_FLAG} 2>&1) > "$LOG/cargo-workspace.txt" || status=1
fi

if wants app; then
  APP="$ROOT/app/src-tauri"
  targets=""
  if [ -n "${ARMILLARY_APP_PART:-}" ]; then
    # One part of the test programs, so CI can run them on machines of their own. They are dealt out in turn, so
    # a new file in tests/ always lands in a part.
    part="${ARMILLARY_APP_PART%/*}"; parts="${ARMILLARY_APP_PART#*/}"
    [ "$part" -ge 1 ] && [ "$part" -le "$parts" ] || { echo "ARMILLARY_APP_PART must look like 1/2" >&2; exit 2; }
    [ ! -e "$APP/src/lib.rs" ] || { echo "the app crate has a library now: add --lib and --doc to its parts" >&2; exit 2; }
    names="--bins"
    for t in "$APP"/tests/*.rs; do [ -e "$t" ] && names="$names --test=$(basename "$t" .rs)"; done
    for t in "$APP"/tests/*/main.rs; do [ -e "$t" ] && names="$names --test=$(basename "$(dirname "$t")")"; done
    i=0
    for t in $names; do
      [ $((i % parts + 1)) -eq "$part" ] && targets="$targets $t"
      i=$((i + 1))
    done
    # Without a name cargo would run everything, so an empty part is a mistake, never a green run.
    [ -n "$targets" ] || { echo "app part $part of $parts holds no test programs" >&2; exit 2; }
    echo "app part $part of $parts:$targets"
  fi
  # A plain `cargo test` builds the examples too, and a test starts one of them; with named targets it does not.
  # The targets are separate words on purpose.
  (cd "$APP" && { [ -z "$targets" ] || cargo build ${OFFLINE_FLAG:+$OFFLINE_FLAG} --examples; } &&
    cargo test ${OFFLINE_FLAG:+$OFFLINE_FLAG} $targets) > "$LOG/cargo-app.txt" 2>&1 || status=1
fi

if wants web; then
  # Typecheck and test every package that names vitest.
  for d in "$ROOT/app" "$ROOT/design" "$ROOT"/ui/*; do
    grep -qs '"vitest"' "$d/package.json" || continue
    p="${d#"$ROOT"/}"
    name="$(echo "$p" | tr / -)"
    if ! (cd "$d" && npm run typecheck) > "$LOG/typecheck-$name.txt" 2>&1; then
      printf 'Typecheck failed: %s (see %s)\n' "$p" "$LOG/typecheck-$name.txt" >&2
      status=1
    fi
    (cd "$d" && npx vitest run) > "$LOG/vitest-$name.txt" 2>&1 || status=1
  done
fi

if wants release; then
  # The release script, in a folder with a space (prints its own ok or FAIL line)
  bash "$ROOT/tools/build-release.test.sh" > "$LOG/build-release.txt" 2>&1 || status=1
  tail -1 "$LOG/build-release.txt"
fi

echo "suite                    passed  failed  ignored"
for f in "$LOG"/cargo-workspace.txt "$LOG"/cargo-app.txt; do
  [ -f "$f" ] || continue
  grep -h "^test result:" "$f" | awk -v n="$(basename "$f" .txt)" '
    { for (i = 1; i <= NF; i++) { if ($i ~ /^passed;?$/) p += $(i-1); if ($i ~ /^failed;?$/) fl += $(i-1); if ($i ~ /^ignored;?$/) ig += $(i-1) } }
    END { printf "%-24s %6d  %6d  %7d\n", n, p, fl, ig }'
done
rm -f "$LOG/vitest-summary.txt"
for f in "$LOG"/vitest-*.txt; do
  [ -f "$f" ] || continue
  # vitest prints e.g. "      Tests  96 passed (96)" or "Tests  2 failed | 94 passed (96)"
  sed 's/\x1b\[[0-9;]*m//g' "$f" | grep -E "^ +Tests +" | tail -1 | awk -v n="$(basename "$f" .txt)" '
    { p = 0; fl = 0; for (i = 1; i <= NF; i++) { if ($i == "passed") p = $(i-1); if ($i == "failed") fl = $(i-1) } }
    END { printf "%-24s %6d  %6d  %7d\n", n, p, fl, 0 }'
done | tee "$LOG/vitest-summary.txt" >/dev/null
cat "$LOG/vitest-summary.txt"
{
  for f in "$LOG"/cargo-workspace.txt "$LOG"/cargo-app.txt; do [ -f "$f" ] && grep -h "^test result:" "$f"; done | awk '
    { for (i = 1; i <= NF; i++) { if ($i ~ /^passed;?$/) p += $(i-1); if ($i ~ /^failed;?$/) fl += $(i-1) } }
    END { print p, fl }'
  awk '{ p += $2; fl += $3 } END { print p, fl }' "$LOG/vitest-summary.txt"
} | awk '{ p += $1; fl += $2 } END { printf "TOTAL                    %6d  %6d\n", p, fl }'
exit $status
