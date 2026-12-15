#!/usr/bin/env bash
# Phase 2 CI gates (offline, reproducible on macOS/Linux POSIX).
# No git commit/push/fetch/remote actions; read-only checks plus local builds.
#
# Gates: cargo fmt/clippy/test/build (debug+release, sqlite link, --version),
# offline dependency/license audit, unsafe audit, plugin-host boundary audit,
# oracle submodule cleanliness + 19/19 conformance, focused Python regression,
# bridge tests (if present), docs/schema validation, oracle selfcheck, parity
# unit tests, and the differential parity harness (--all).

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
CORE_RS="$ROOT/phase2/core-rs"
PARITY_DIR="$ROOT/phase2/parity"
CI_DIR="$ROOT/phase2/ci"
REPORTS_DIR="$PARITY_DIR/reports"
PY="${PHASE2_PYTHON:-/usr/bin/python3}"
ORACLE_PY="${PHASE2_ORACLE_PYTHON:-$ROOT/grounded-kernel/.venv/bin/python}"
EXPECTED_HEAD="d147e8fc9b4e7b81fe915636bb87f88753635bd8"

GATE_TOTAL=0
GATE_PASSED=0
GATE_FAILED=""

run_gate() {
  local name="$1"
  local fn="$2"
  GATE_TOTAL=$((GATE_TOTAL + 1))
  echo
  echo "=== GATE: $name ==="
  if "$fn"; then
    echo "--- PASS: $name"
    GATE_PASSED=$((GATE_PASSED + 1))
  else
    local rc=$?
    echo "--- FAIL: $name (exit $rc)"
    if [ -z "$GATE_FAILED" ]; then
      GATE_FAILED="$name"
    else
      GATE_FAILED="$GATE_FAILED, $name"
    fi
  fi
}

gate_fmt() {
  ( cd "$CORE_RS" && cargo fmt --check )
}

gate_clippy() {
  ( cd "$CORE_RS" && cargo clippy --locked --offline --all-targets -- -D warnings )
}

gate_test() {
  ( cd "$CORE_RS" && cargo test --locked --offline )
}

gate_build() {
  ( cd "$CORE_RS" && cargo build --locked --offline ) || return 1
  ( cd "$CORE_RS" && cargo build --release --locked --offline ) || return 1
  local bin="$CORE_RS/target/debug/gkh-core-rs"
  if [ ! -x "$bin" ]; then
    echo "debug binary not found: $bin"
    return 1
  fi
  local version
  version="$("$bin" --version)" || return 1
  echo "version: $version"
  if [ "$version" != "gkh-core-rs 0.1.0 (gkh-phase2/1.0)" ]; then
    echo "unexpected --version output"
    return 1
  fi
  local linked=""
  if command -v otool >/dev/null 2>&1; then
    linked="$(otool -L "$bin")" || return 1
  elif command -v ldd >/dev/null 2>&1; then
    linked="$(ldd "$bin")" || return 1
  else
    echo "neither otool nor ldd available to verify libsqlite3 link"
    return 1
  fi
  printf '%s\n' "$linked"
  case "$linked" in
    *sqlite3*) : ;;
    *)
      echo "binary does not link against sqlite3"
      return 1
      ;;
  esac
  local rbin="$CORE_RS/target/release/gkh-core-rs"
  if [ ! -x "$rbin" ]; then
    echo "release binary not found: $rbin"
    return 1
  fi
  return 0
}

gate_audit_deps() {
  "$PY" "$CORE_RS/scripts/audit_deps.py" --manifest-path "$CORE_RS/Cargo.toml"
}

gate_audit_unsafe() {
  "$PY" "$CORE_RS/scripts/audit_unsafe.py" --src-dir "$CORE_RS/src"
}

gate_audit_boundary() {
  "$PY" "$CI_DIR/audit_boundary.py" --plugin-host "$ROOT/phase2/bridge/plugin_host.py"
}

gate_oracle_clean() {
  local head status
  head="$(git -C "$ROOT/grounded-kernel" rev-parse HEAD)" || return 1
  echo "submodule HEAD: $head"
  if [ "$head" != "$EXPECTED_HEAD" ]; then
    echo "unexpected submodule HEAD (expected $EXPECTED_HEAD)"
    return 1
  fi
  status="$(git -C "$ROOT/grounded-kernel" status --porcelain)" || return 1
  if [ -n "$status" ]; then
    echo "submodule tracked tree is dirty:"
    printf '%s\n' "$status"
    return 1
  fi
  local out rc
  out="$("$ORACLE_PY" "$ROOT/experiments/conformance/runner.py" 2>&1)"
  rc=$?
  printf '%s\n' "$out" | tail -25
  if [ "$rc" -ne 0 ]; then
    return "$rc"
  fi
  case "$out" in
    *"SUMMARY total=19 passed=19 failed=0 skipped=0"*) : ;;
    *)
      echo "conformance summary is not 19/19 skipped=0"
      return 1
      ;;
  esac
  return 0
}

gate_python_regression() {
  ( cd "$ROOT/grounded-kernel" && "$ORACLE_PY" -m unittest \
      tests.test_receipts tests.test_ledger_local_first tests.test_context_graph )
}

gate_bridge_tests() {
  local found=0
  local f
  for f in "$ROOT"/phase2/bridge/tests/test_*.py; do
    if [ -f "$f" ]; then
      found=1
      break
    fi
  done
  if [ "$found" -eq 0 ]; then
    echo "SKIP: no phase2/bridge/tests/test_*.py present"
    return 0
  fi
  ( cd "$ROOT" && "$PY" -m unittest discover -s phase2/bridge/tests -v )
}

gate_docs_schemas() {
  "$PY" - "$ROOT" <<'PY'
import json
import sys
from pathlib import Path

root = Path(sys.argv[1])
sys.path.insert(0, str(root / "phase2" / "parity"))
import schema_check

schema_dir = root / "phase2" / "schemas"
for name in ("scenario.schema.json", "result.schema.json", "plugin-bridge.schema.json"):
    data = json.loads((schema_dir / name).read_text(encoding="utf-8"))
    assert isinstance(data, dict), name
    print(f"schema parses: {name}")

scenario_schema = json.loads((schema_dir / "scenario.schema.json").read_text(encoding="utf-8"))
files = sorted((root / "phase2" / "parity" / "scenarios").glob("*.json"))
if not files:
    print("no scenario files found", file=sys.stderr)
    sys.exit(1)
errors = 0
for path in files:
    data = json.loads(path.read_text(encoding="utf-8"))
    errs = schema_check.validate(data, scenario_schema)
    if errs:
        errors += 1
        print(f"INVALID {path.name}: {errs[:3]}")
print(f"scenarios validated: {len(files)} valid={len(files) - errors} invalid={errors}")
sys.exit(1 if errors else 0)
PY
}

gate_oracle_selfcheck() {
  mkdir -p "$REPORTS_DIR"
  "$PY" "$PARITY_DIR/oracle_selfcheck.py" \
    --scenario-dir "$PARITY_DIR/scenarios" \
    --oracle-python "$ORACLE_PY" \
    --out "$REPORTS_DIR/oracle_selfcheck.json"
}

gate_parity_tests() {
  ( cd "$ROOT" && "$PY" -m unittest discover -s phase2/parity/tests -v )
}

gate_parity_harness() {
  mkdir -p "$REPORTS_DIR"
  "$PY" "$PARITY_DIR/run_parity.py" --all \
    --scenario-dir "$PARITY_DIR/scenarios" \
    --oracle-python "$ORACLE_PY" \
    --rust-bin "$CORE_RS/target/debug/gkh-core-rs" \
    --json-out "$REPORTS_DIR/last_run.json" \
    --md-out "$REPORTS_DIR/last_run.md"
}

gate_submodule_after() {
  local head status
  head="$(git -C "$ROOT/grounded-kernel" rev-parse HEAD)" || return 1
  [ "$head" = "$EXPECTED_HEAD" ] || {
    echo "submodule HEAD changed: $head"
    return 1
  }
  status="$(git -C "$ROOT/grounded-kernel" status --porcelain)" || return 1
  if [ -n "$status" ]; then
    echo "submodule tracked tree is dirty after gates:"
    printf '%s\n' "$status"
    return 1
  fi
  echo "submodule clean: $head"
  return 0
}

echo "Phase 2 CI gates (offline); repo root: $ROOT"
run_gate fmt gate_fmt
run_gate clippy gate_clippy
run_gate test gate_test
run_gate build gate_build
run_gate audit_deps gate_audit_deps
run_gate audit_unsafe gate_audit_unsafe
run_gate audit_boundary gate_audit_boundary
run_gate oracle_clean gate_oracle_clean
run_gate python_regression gate_python_regression
run_gate bridge_tests gate_bridge_tests
run_gate docs_schemas gate_docs_schemas
run_gate oracle_selfcheck gate_oracle_selfcheck
run_gate parity_tests gate_parity_tests
run_gate parity_harness gate_parity_harness
run_gate submodule_after gate_submodule_after

echo
echo "CI SUMMARY total=$GATE_TOTAL passed=$GATE_PASSED failed=$((GATE_TOTAL - GATE_PASSED))"
if [ "$GATE_PASSED" -ne "$GATE_TOTAL" ]; then
  echo "failed gates: $GATE_FAILED"
  exit 1
fi
echo "ALL PHASE 2 CI GATES PASSED"
exit 0
