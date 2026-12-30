#!/usr/bin/env bash
# Exercise the audit entry point with controlled cargo-tree output and scan errors.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FIXTURE="$(mktemp -d)"
LABEL="test-$(basename "$FIXTURE")"
OUT="/tmp/reinhardt-dependency-feature-audit/$LABEL"
trap 'rm -rf "$FIXTURE" "$OUT"' EXIT
export REAL_RG="$(command -v rg)"
mkdir -p "$FIXTURE/bin"

cat > "$FIXTURE/bin/cargo" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == tree ]]
if [[ " $* " == *" -e normal,build "* ]] && [[ "${AUDIT_CASE}" == forbidden ]]; then
  printf 'reinhardt-admin v0.4.0-alpha.23\n'
  # More than a pipe buffer of sorted data after the forbidden match.
  # The normal-only graph remains small to isolate the forbidden check.
  for ((i=0; i<2000; i++)); do
    printf 'synthetic-crate-%04d v1.0.0 (%0500d)\n' "$i" 0
  done
else
  printf 'ordinary-crate v1.0.0\n'
fi
MOCK
cat > "$FIXTURE/bin/rg" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${AUDIT_CASE}" == scan_error && " $* " == *'reinhardt-pages|reinhardt-admin'* ]]; then
  exit 2
fi
exec "$REAL_RG" "$@"
MOCK
chmod +x "$FIXTURE/bin/"{cargo,rg}

run_audit() {
  local scenario="$1" expected="$2" message="${3:-}" rc=0
  (
    cd "$ROOT"
    PATH="$FIXTURE/bin:$PATH" AUDIT_CASE="$scenario" \
      bash scripts/dependency-feature-audit.sh "$LABEL"
  ) >"$FIXTURE/$scenario.log" 2>&1 || rc=$?
  if [[ "$rc" != "$expected" ]]; then
    cat "$FIXTURE/$scenario.log" >&2
    echo "FAIL: $scenario expected exit $expected, got $rc" >&2
    return 1
  fi
  if [[ -n "$message" ]] && ! grep -Fq "$message" "$FIXTURE/$scenario.log"; then
    cat "$FIXTURE/$scenario.log" >&2
    echo "FAIL: $scenario missing diagnostic: $message" >&2
    return 1
  fi
  echo "PASS: $scenario"
}

FAIL=0
run_audit clean 0 || FAIL=1
[[ "$(wc -l < "$OUT/summary.tsv")" -eq 31 ]] || FAIL=1
run_audit forbidden 1 'forbidden crate(s) present in normal+build graph: reinhardt-admin' || FAIL=1
run_audit scan_error 2 'forbidden dependency scan failed' || FAIL=1
exit "$FAIL"
