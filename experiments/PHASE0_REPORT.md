# Phase 0 Report — Baseline Freeze & Instrumentation

**Status:** Complete, with documented environment limitations
**Date:** 2026-12-14 UTC
**Oracle revision:** `grounded-kernel` submodule `d147e8fc9b4e7b81fe915636bb87f88753635bd8`
**Parent revision before Phase 0 commit:** `ce46e4e181c1f78c11b1e6036777370f24c18a66`

---

## 1. Deliverables

| Planned deliverable | Location | Result |
| :--- | :--- | :--- |
| Baseline receipt | `experiments/runs/phase0-baseline/baseline.json`, `experiments/PHASE0_BASELINE.md` | Captured with raw logs |
| Parity-surface inventory | `experiments/PARITY_SURFACE.md` | 801 lines; verbs, contracts, schemas, env/runtime risks, parity table, Phase 2 slices |
| Run-manifest schema + tooling | `experiments/manifest.schema.json`, `experiments/tools/run_manifest.py`, `experiments/README.md` | Implemented; stdlib-only; 32 tests passing |
| Development eval set + hashes | `experiments/dev_eval/tasks.json`, `experiments/configs/phase0-dev-eval.json`, `experiments/configs/phase0-dev-eval.sha256`, `experiments/DEV_EVAL.md` | 14 tasks; 11 validation checks pass; sealed held-out hash verified unchanged |
| Golden fixture corpus | `experiments/conformance/` | 19 cases, 19/19 passing, deterministic across 4 fresh runs |
| Experiment ledger integration | `experiments/configs/phase0-baseline.json`, `experiments/runs/phase0-baseline/manifest.json`, `experiments/results.tsv` | One honest baseline row recorded; manifest + ledger validate |

---

## 2. Measured baseline

### Python oracle verification

| Check | Command | Result |
| :--- | :--- | :--- |
| Banned-pattern lint | `.venv/bin/python scripts/banned_patterns_lint.py` | **PASS** — 82 files scanned, 0 violations |
| Full unittest discovery | `.venv/bin/python -m unittest discover -s tests` | **FAILED (environment)** — 938 ran, 705 passed derived, 120 skipped, 9 failures, 104 errors, 45.116s |
| Conformance corpus | `grounded-kernel/.venv/bin/python experiments/conformance/runner.py` | **PASS** — 19 passed, 0 failed, 0 skipped |
| Dev-eval validation | `python3 experiments/dev_eval/validate_dev_eval.py` | **PASS** — 11 checks |
| MLOps harness tests | `/usr/bin/python3 -m unittest discover -s experiments/tests` | **PASS** — 32 tests |

The 113 non-passing oracle tests are environment-dependent on this host:
- 104 errors: missing `magellan`/`atheneum` CLIs and `~/.magellan` code-index DBs.
- 9 failures: 5 from macOS bash 3.2 lacking `mapfile`, 2 from missing `magellan` CLI on PATH, 1 from missing `python` shim on PATH, and 1 from a macOS `/var` vs `/private/var` symlink path mismatch.

See `experiments/PHASE0_BASELINE.md` for exact classification and raw logs under `experiments/runs/phase0-baseline/logs/`.

### Development eval set

- 14 tasks, split `development`: 4 repo lookups, 2 Python code edits, 2 JS/TS code edits, 4 negative/abstention probes, 2 GCOT behaviour probes.
- All 14 are mechanically checkable; all 14 currently require an LLM endpoint to generate the agent trajectory.
- Pinned `tasks.json` SHA-256: `2a50109d59256c82f16565e565b591a83c2a8af3db694b8d4593c4b9c7a3a2a7`.
- Sealed tasks SHA-256 verified as unchanged: `0cc34444ceb0e3878729cdaf61fb63784a6b0e8db3a46dfcfaac58f45e8fd003`.
- LLM baseline metrics: **UNAVAILABLE** — no `GKH_LLM_BASE_URL`/`GKH_LLM_API_KEY`/`GKH_LLM_MODEL` configured, and local `127.0.0.1:8080` refused connection. No success/wrong-claim/token/cost scores were fabricated.

### Conformance determinism

Three recorded fresh-process runs plus a PM verification run all exited 0 with identical stdout SHA-256:
`21d56ee8c12ebded823a1b44dc503e86659856a2ae942dbab1ecd45d08abf43b`
(`19 passed, 0 failed, 0 skipped`). Volatile subprocess `duration_ms`, timestamps, temp paths, and sealed receipt hashes are normalized while substantive hash validity is still asserted.

---

## 3. Key parity risks surfaced

1. Dynamic Python plugins/tools execute arbitrary Python in-process with full host access; the Rust boundary must decide embedded CPython vs sidecar and enforce host permissions/receipts.
2. In-process file verb receipts are unsealed (`sha256 == ""`, `prev_sha256 == ""`) while subprocess receipts are sealed; `RemoteKernelProxy` drops seals. Preserve or explicitly version this contract.
3. `make_response` mutates caller payloads during budget truncation; truncation has specific list/string behavior to pin.
4. Local-first ledger quirk: `ledger_append` writes local journal even when atheneum is unavailable and returns `available: false`; `ledger_verify` can still PASS locally.
5. Platform assumptions: POSIX process groups/signals, `fcntl`, bash/grep, `/tmp`; `driver.py` injects machine-specific env defaults at import time.
6. Receipt hashes include `duration_ms`, so live subprocess receipt hash equality must be verified by recomputation rather than pinned literals.

---

## 4. Gate G0 assessment

**G0 criteria from `plan.md`:**
- Baseline reproducible from clean checkout — **met** for documented commands/environment; full suite result is honestly recorded as environment-blocked.
- Full suite and lint green (or pre-existing failures catalogued) — **met via exception**: lint green; full-suite failures/errors are catalogued and environment-only.
- Sealed held-out set untouched — **met**: hash matches expected; no held-out content read or used.
- Instrumentation rails implemented — **met**: manifest/ledger tooling, config/artifact hashing, dev set validation, conformance determinism, and real baseline run record.

**Decision:** Proceed to Phase 1 preparation (adapter protocol spike), while treating the following as explicit Phase 1/CI prerequisites or tracked risks:
- Provision/install `magellan` + `atheneum` or containerize the oracle test environment so the full suite can reach a green baseline; fix or document the macOS bash 3.2 and `/private/var` test issues.
- Configure a model endpoint (or local llama.cpp server) before any model-dependent baseline/paired eval metrics can be captured.
- Keep the sealed held-out set untouched until the final Phase 5 evaluation.
