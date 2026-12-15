#!/bin/sh
# Phase 3 offline CI gate (no network, no LLM, no git writes).
#
# Gates: schemas, host fmt/clippy/test/build (debug+release), runtimes syntax
# and static audits, Phase 2 oracle conformance 19/19 + submodule clean,
# deterministic conformance/security C01-C58, prompt parity, deferred-eval/
# no-LLM checks, and actual measurements when the host is available.
#
# Writes only phase3/ci/last_run.txt plus normal harness/measurement artifacts.
# Exit 0 only if every applicable gate passes; 1 on failure; 2 if the host/
# runtimes are still pending (reported honestly, never as a pass).

set -u

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
CI_DIR="$ROOT/phase3/ci"
OUT="$CI_DIR/last_run.txt"
mkdir -p "$CI_DIR"
: > "$OUT"

NODE=${GKH_NODE:-$(command -v node 2>/dev/null || true)}
PY="$ROOT/grounded-kernel/.venv/bin/python"
HOST="$ROOT/phase3/host-rs/target/debug/gkh-code-mode-host"
RUNTIMES="$ROOT/phase3/runtimes"
FAILED=0
PENDING=0

log() {
    printf '%s\n' "$*" | tee -a "$OUT"
}

record() {
    # record NAME STATUS DETAIL
    printf '%-38s %-8s %s\n' "$1" "$2" "${3:-}" | tee -a "$OUT"
}

step() {
    # step NAME COMMAND...
    name=$1
    shift
    log ""
    log "### $name"
    log "\$ $*"
    "$@" >>"$OUT" 2>&1
    rc=$?
    if [ "$rc" -eq 0 ]; then
        record "$name" PASS
    else
        record "$name" FAIL "exit=$rc"
        FAILED=1
    fi
    return 0
}

cd "$ROOT" || exit 2
log "GKH Phase 3 CI gate"
log "started: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
log "root: $ROOT"
log "node: ${NODE:-MISSING}"
log "python: $PY"
log "host: $HOST"

# ---- schemes / static syntax ------------------------------------------------
log ""
log "### schema_json_parse"
if /usr/bin/python3 - <<'PY' >>"$OUT" 2>&1
import glob, json
for path in sorted(glob.glob("phase3/schemas/*.json")):
    with open(path, encoding="utf-8") as fh:
        json.load(fh)
print("schemas ok")
PY
then record "schema_json_parse" PASS; else record "schema_json_parse" FAIL; FAILED=1; fi

if [ -f "$RUNTIMES/js_runner.js" ]; then
    step "runtimes_node_syntax" "$NODE" --check "$RUNTIMES/js_runner.js"
else
    record "runtimes_node_syntax" PENDING "js_runner.js missing"
    PENDING=1
fi
if [ -f "$RUNTIMES/python_runner.py" ] && [ -x "$PY" ]; then
    step "runtimes_python_syntax" "$PY" -c \
        'import builtins,sys; p="phase3/runtimes/python_runner.py"; compile(open(p,encoding="utf-8").read(),p,"exec"); print("python runner syntax ok")'
else
    record "runtimes_python_syntax" PENDING "python_runner.py or venv python missing"
    PENDING=1
fi

# ---- host build/quality gates ----------------------------------------------
if [ ! -d "$ROOT/phase3/host-rs" ] || [ ! -f "$ROOT/phase3/host-rs/Cargo.toml" ]; then
    record "host_present" PENDING "phase3/host-rs missing"
    PENDING=1
else
    step "host_fmt" sh -c \
        'cd phase3/host-rs && cargo fmt --check'
    step "host_clippy" sh -c \
        'cd phase3/host-rs && cargo clippy --locked --offline --all-targets -- -D warnings'
    step "host_test" sh -c \
        'cd phase3/host-rs && cargo test --locked --offline'
    step "host_build_debug" sh -c \
        'cd phase3/host-rs && cargo build --locked --offline'
    step "host_build_release" sh -c \
        'cd phase3/host-rs && cargo build --release --locked --offline'
    if [ -x "$HOST" ]; then
        step "host_version" "$HOST" --version
    fi
fi

# ---- oracle conformance + submodule clean ----------------------------------
if [ -x "$PY" ] && [ -f "$ROOT/experiments/conformance/runner.py" ]; then
    step "oracle_conformance_19" "$PY" experiments/conformance/runner.py
else
    record "oracle_conformance_19" PENDING "oracle runner or venv python missing"
    PENDING=1
fi
BEFORE=$(git -C grounded-kernel status --porcelain 2>&1)
if [ -z "$BEFORE" ]; then
    record "submodule_clean_before" PASS
else
    record "submodule_clean_before" FAIL "grounded-kernel has local changes"
    printf '%s\n' "$BEFORE" >>"$OUT"
    FAILED=1
fi

# ---- conformance harness ----------------------------------------------------
if [ -x "$HOST" ] && [ -n "$NODE" ] && [ -x "$PY" ] && [ -f "$RUNTIMES/js_runner.js" ] && [ -f "$RUNTIMES/python_runner.py" ]; then
    step "conformance_C01_C58" /usr/bin/python3 phase3/conformance/run_conformance.py \
        --all --skip-build \
        --node "$NODE" --python "$PY" --runtimes-dir "$RUNTIMES"
    CONFORMANCE_JSON="$ROOT/phase3/conformance/reports/last_run.json"
    if [ -f "$CONFORMANCE_JSON" ]; then
        if /usr/bin/python3 - "$CONFORMANCE_JSON" <<'PY' >>"$OUT" 2>&1
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
t = d["totals"]
print("conformance totals:", t)
assert t["passed"] == 58 and t["failed"] == 0 and t["pending"] == 0, t
PY
        then record "conformance_totals_58" PASS; else
            record "conformance_totals_58" FAIL "not 58/58"; FAILED=1
        fi
    fi
else
    record "conformance_C01_C58" PENDING "host/runtimes/python/node unavailable"
    PENDING=1
fi

# ---- prompt parity + deferred eval -----------------------------------------
step "prompt_parity" /usr/bin/python3 phase3/eval/prompt_parity.py
step "prompt_parity_unittest" /usr/bin/python3 phase3/eval/test_prompt_parity.py
step "receipt_seal_unittest" /usr/bin/python3 phase3/conformance/test_seals.py
log ""
log "### eval_deferred_status"
if /usr/bin/python3 phase3/eval/eval_driver.py --status >>"$OUT" 2>&1; then
    if grep -q '"eval_status": "DEFERRED_NO_ENDPOINT"' "$ROOT/phase3/eval/last_run.json" 2>/dev/null; then
        record "eval_deferred_status" PASS "DEFERRED_NO_ENDPOINT, 0 model calls"
    else
        record "eval_deferred_status" FAIL "endpoint unexpectedly configured or status missing"
        FAILED=1
    fi
else
    record "eval_deferred_status" FAIL "eval_driver --status failed"
    FAILED=1
fi
# No fabricated Phase 3 ledger row / no secrets or live endpoints in phase3.
if grep -q $'\tphase3\t' "$ROOT/experiments/results.tsv" 2>/dev/null; then
    record "no_fabricated_eval_row" FAIL "results.tsv contains a phase3 row"
    FAILED=1
else
    record "no_fabricated_eval_row" PASS
fi
if grep -R -I -n -E '\bsk-(proj-)?[A-Za-z0-9_-]{16,}|github_pat_[A-Za-z0-9_]{20,}|-----BEGIN [A-Z ]*PRIVATE KEY-----' \
        "$ROOT/phase3/eval" "$ROOT/phase3/measurements" \
        "$ROOT/phase3/conformance" >>"$OUT" 2>&1; then
    record "no_secret_literals" FAIL "secret-like literal in phase3 artifacts/code"
    FAILED=1
else
    record "no_secret_literals" PASS
fi
if /usr/bin/python3 - "$ROOT/phase3/eval/last_run.json" <<'PY' >>"$OUT" 2>&1
import json, sys
try:
    d = json.load(open(sys.argv[1], encoding="utf-8"))
except Exception:
    d = {}
assert d.get("model_calls_made", 0) == 0, "unexpected model calls"
print("model_calls_made=0" if d else "no eval run recorded")
PY
then record "no_model_calls" PASS; else record "no_model_calls" FAIL; FAILED=1; fi

# ---- measurements -----------------------------------------------------------
if [ -x "$HOST" ] && [ -n "$NODE" ] && [ -x "$PY" ] && [ -f "$RUNTIMES/js_runner.js" ] && [ -f "$RUNTIMES/python_runner.py" ]; then
    step "measurements" /usr/bin/python3 phase3/measurements/measure.py \
        --host "$HOST" --node "$NODE" --python "$PY" --runtimes-dir "$RUNTIMES" \
        --repeats 5
    if /usr/bin/python3 - "$ROOT/phase3/measurements/latest.json" <<'PY' >>"$OUT" 2>&1
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
assert d["status"] in ("COMPLETE", "PARTIAL"), d["status"]
assert d["startup_ms"]["n"] >= 1
assert d["per_language"]["javascript"]["wall_ms"]["n"] >= 1
assert d["per_language"]["python"]["wall_ms"]["n"] >= 1
print("measurements present; status=%s pending=%r"
      % (d["status"], d.get("pending_fields")))
PY
    then record "measurements_fresh" PASS; else
        record "measurements_fresh" FAIL "latest measurements not complete"; FAILED=1
    fi
else
    record "measurements" PENDING "host/runtimes unavailable"
    PENDING=1
fi

AFTER=$(git -C grounded-kernel status --porcelain 2>&1)
if [ -z "$AFTER" ]; then
    record "submodule_clean_after" PASS
else
    record "submodule_clean_after" FAIL "grounded-kernel has local changes"
    printf '%s\n' "$AFTER" >>"$OUT"
    FAILED=1
fi

log ""
log "finished: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
if [ "$FAILED" -ne 0 ]; then
    log "RESULT: FAIL"
    exit 1
fi
if [ "$PENDING" -ne 0 ]; then
    log "RESULT: PENDING (host/runtimes unavailable; not a pass)"
    exit 2
fi
log "RESULT: PASS"
exit 0
