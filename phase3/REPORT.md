# Phase 3 Report — Sandboxed JS/TS Code-Mode Prototype

**Status:** Implementation, conformance/security and measurement complete.
**G3 adoption decision:** **Deferred** — model-dependent paired evals were not run (no endpoint configured); Python remains the default code mode.
**Date:** 2026-12-15 UTC
**Oracle revision:** `grounded-kernel` submodule `d147e8fc9b4e7b81fe915636bb87f88753635bd8` (unchanged)
**LLM work:** Deferred; `model_calls_made=0`, no baseline fabricated.

---

## 1. Deliverables

| Deliverable | Location |
| :--- | :--- |
| Code-mode contract + schemas | `phase3/CODE_MODE_CONTRACT.md`, `phase3/schemas/*.json` |
| Rust host (`gkh-code-mode-host`) | `phase3/host-rs/` |
| Node permission-model JS runner | `phase3/runtimes/js_runner.js` |
| Python comparison runner | `phase3/runtimes/python_runner.py` |
| Conformance/security harness + 58 cases | `phase3/conformance/` |
| Deferred paired-eval scaffold + prompt parity | `phase3/eval/` |
| CI gates + measurements | `phase3/ci/`, `phase3/measurements/` |
| Architecture/usage docs | `phase3/README.md`, `phase3/eval/EVAL_PLAN.md` |

Implemented:

- One shared NDJSON JSON-RPC code-mode protocol for JS and Python, with host-owned kernel session, verb whitelist (core 8), budgets, limits, receipts/provenance, console capture, snapshots and structured errors.
- JS execution in a fresh `vm` context inside Node’s permission model (`--permission`; no writable/child-process/worker/network allowances), async `k.*` calls, compile-only extraction and explicit console output.
- Python comparison runner using `-I -B` and restricted globals, sync `k.*` calls, honest non-OS-sandbox caveat.
- Extraction CLI for language/generic fences and compile-validated bare code; prose/XML/unknown-language handling stays non-executing.
- Deterministic fixture/session isolation, timeout/process-group kill, no runtime respawn after timeout/crash, output/frame/source/call caps.
- Deferred eval infrastructure: matched templates, prompt-parity measurement, paired metrics schema/report writer and manifest dry run.

---

## 2. Verification results

### Conformance/security

Command:
```bash
python3 phase3/conformance/run_conformance.py --all \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes
```

Result: **58/58 cases passed, 0 failed, 0 pending, 0 skipped**, including:
- JS/Python parity for `read`, `write`, `patch`, `edit`, `exec`, `search`, `status`, `audit_deliverables` and multi-call sequences.
- Step receipts sealed/deduped as audit copies while `responses[]` remain exact Phase 2 responses (including unsealed in-process receipts); sealed response receipts independently verified.
- Budgets, max calls, invalid/unknown verbs, syntax/runtime errors, console capture, output caps, extraction cases.
- Infinite-loop timeout + process-group kill, in-flight `k.exec` timeout clamp, no respawn, no orphan processes or leftover temp dirs.
- Node permission model blocks fs read/write, child process and workers with `ERR_ACCESS_DENIED`; JS globals/`require`/dynamic import/fetch/vm-escape probes contained under the documented defense-in-depth model.
- Python forbidden imports/dunder/construct checks; honest caveat that Python is not OS-sandboxed.
- Plugin mode rejected (`allow_plugins:true` unsupported), scenario/result/RPC/extraction schemas validate, host stdout purity, runtime/static source audits.

### Host tests / CI

- Rust host: `cargo fmt --check`, clippy `-D warnings`, **30/30 tests** (18 unit + 12 integration), debug/release offline builds all pass.
- `bash phase3/ci/check_phase3.sh`: **PASS** (`phase3/ci/last_run.txt`) across schema/runtime syntax, host gates, oracle conformance 19/19, submodule clean before/after, conformance 58/58, prompt parity, receipt-seal tests, deferred-eval/no-model-call checks and measurements freshness.
- No model/network calls; oracle submodule untouched and clean.

### Measurements

Actual (`phase3/measurements/latest.md`):

| Measurement | Result |
| :--- | ---: |
| Host `--version` startup median | 16 ms |
| JS `k.status()` median wall / peak RSS | 52 ms / ~61.8 MB |
| Python `k.status()` median wall / peak RSS | 37 ms / ~25.0 MB |
| Observation tokens per language | 651 |
| Extraction CLI median | 34 ms |
| Prompt parity (heuristic) | PASS — max 1-token delta across 11 tasks; real tokenizer unavailable |

### Python non-regression

- `grounded-kernel` submodule unchanged and clean at `d147e8f`.
- Phase 0 conformance 19/19 before/after.
- Full Python unittest suite: 938 ran, 9 failures, 104 errors, 119 skipped — identical environment-blocked baseline as Phases 0/2 (missing magellan/atheneum DB/CLI, python shim, macOS bash 3.2, `/var` symlink path); no new failure classes.

---

## 3. Honest security boundaries

- **JS:** Node permission model is process-level defense-in-depth; `vm` is not a hard security boundary. A deliberate vm escape could reach capabilities the Node process retains. No secrets/session env are exposed; all kernel effects go through host-brokered, receipted verbs.
- **Python:** restricted globals/AST checks deter accidents but are not a sandbox; model code runs with the runner user’s OS privileges. Phase 3 eval reports must state this.
- **`k.exec`:** a brokered, receipted subprocess capability, not a sandbox.
- Future hardening: OS sandbox/container for both, or WASM/QuickJS runtime with explicit RPC ABI.

---

## 4. Deferred G3 decision

The preregistered eval plan (`phase3/eval/EVAL_PLAN.md`) requires paired Python-vs-JS runs on the development task subset (including JS/TS tasks and negative/overclaim probes), across at least two model families, with success, wrong-claim, tokens, latency and cost metrics. Current status:

- `eval_status: DEFERRED_NO_ENDPOINT`
- `model_calls_made: 0`
- No success/wrong-claim/token/cost baseline exists; none was fabricated.
- Prompt parity passes heuristically; real tokenizer measurement is `UNAVAILABLE_NO_MODEL_TOKENIZER`.

**No G3 pass/fail/adoption decision is possible yet.** Default remains Python as the sole model-facing code mode; the JS/TS prototype stays optional/prototyped until the deferred model evals are run and the preregistered decision rules are applied.

---

## 5. Next actions

1. When an endpoint and model families are selected, run Phase 3 paired evals exactly per `phase3/eval/EVAL_PLAN.md`, record manifests/receipts and apply the preregistered G3 adoption rules.
2. Keep the established Python default until those results exist.
3. If Phase 3 is adopted, add the JS runtime option to the driver/tooling and document model-facing selection; otherwise archive the prototype and retain Python.
4. Continue Phase 2 module-by-module migration/gap closure (remaining verbs, runtime gaps) independently of the deferred LLM eval work.
