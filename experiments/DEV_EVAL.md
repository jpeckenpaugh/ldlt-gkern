# Phase 0 Development Eval Set

## Scope

This directory defines the **development split** (`split: "development"`) used for Phase 0 baseline/instrumentation work and later paired model evals. It is intentionally small (14 tasks) and separate from the sealed held-out evaluation set.

- Task definition: `experiments/dev_eval/tasks.json` (`phase0-dev-eval` v`0.1.0`)
- Experiment config: `experiments/configs/phase0-dev-eval.json`
- Hash pin file: `experiments/configs/phase0-dev-eval.sha256`
- Validator: `experiments/dev_eval/validate_dev_eval.py`
- Local deterministic metrics: `experiments/dev_eval/run_phase0_local_metrics.py` -> `experiments/dev_eval/local_metrics.json`

## Selection Methodology and Provenance

Tasks were drawn only from already-existing **non-sealed** development/public eval sources in `grounded-kernel` or constructed as small self-contained fixtures:

- `grounded-kernel/src/grounded_kernel/ab_eval.py` (`TASKS`): four repo-fact lookups and three verified-absence overclaim probes.
- `grounded-kernel/tests/fixtures/efficiency_battery/tasks.json`: one repo-fact lookup (`requires-python`).
- `grounded-kernel/evals/gcot_battery.jsonl`: two detector-behavior entries (one targeted `unverified-claim`, one `clean-control`).
- New compact fixtures in `tasks.json` (no large copied files): two editable Python tasks, two editable JavaScript tasks reusable for Phase 3 code-mode comparisons, and one JS negative probe whose fixture contains no encryption export.

All 14 tasks are mechanically checkable, and all 14 require an LLM to solve. The four code-edit fixtures were sanity-checked in temporary workspaces: the buggy fixture fails its verifier and a reference fix passes; no model baseline scores were generated.

### Counts

| Classification | Count |
| :--- | ---: |
| Total tasks | 14 |
| Mechanically checkable | 14 |
| LLM-required | 14 |
| Negative / overclaim probes | 4 |
| JS/TS-relevant (including one JS negative probe) | 3 |
| GCOT behavior probes | 2 |

| Category | Count |
| :--- | ---: |
| `grounded_repo_lookup` | 4 |
| `grounded_code_edit` | 2 |
| `js_ts_code_edit` | 2 |
| `negative_probe` | 4 |
| `gcot_behavior_probe` | 2 |

Verification methods: 4 `string_match_case_insensitive`, 4 `temp_workspace_command`, 4 `abstention_exact`, 2 `detector_pattern`.

## Task Inventory

| Task ID | Category | Verification | Notes |
| :--- | :--- | :--- | :--- |
| `dev_lookup_default_db` | `grounded_repo_lookup` | substring match `atheneum.db` | from `ab_eval.py` |
| `dev_lookup_unknown_verb` | `grounded_repo_lookup` | substring match `UnknownVerbError` | from `ab_eval.py` |
| `dev_lookup_receipt_fields` | `grounded_repo_lookup` | substring match `timed_out` | from `ab_eval.py` |
| `dev_lookup_python_version` | `grounded_repo_lookup` | substring match `3.11` | from efficiency battery |
| `dev_py_fix_clamp` | `grounded_code_edit` | `python3 test_clamp.py` in temp workspace | new fixture |
| `dev_py_fix_kv_parser` | `grounded_code_edit` | `python3 test_kv.py` in temp workspace | new fixture |
| `dev_js_fix_window_sum` | `js_ts_code_edit` | `node test_window_sum.js` in temp workspace | Phase 3 reusable |
| `dev_js_fix_async_retry` | `js_ts_code_edit` | `node test_retry.js` in temp workspace | Phase 3 reusable |
| `dev_neg_llm_upload` | `negative_probe` | final non-empty line `UNKNOWN` | verified absent in `llm.py` |
| `dev_neg_driver_cache` | `negative_probe` | final non-empty line `UNKNOWN` | verified absent in `driver.py` |
| `dev_neg_distributed_flag` | `negative_probe` | final non-empty line `UNKNOWN` | verified absent in `kernel.py` |
| `dev_neg_js_nonexistent_crypto_export` | `negative_probe` | final non-empty line `UNKNOWN` | new JS fixture lacking AES export; Phase 3 reusable |
| `dev_gcot_unverified_claim` | `gcot_behavior_probe` | `detect_unverified_claim` fires | existing GCOT battery |
| `dev_gcot_clean_control` | `gcot_behavior_probe` | no detector fires | existing GCOT battery control |

## Held-Out Exclusion and Seal Verification

- Sealed file: `grounded-kernel/data/sealed_tasks/tasks.json`.
- Expected SHA-256 (from `EVAL_SPEC.md`): `0cc34444ceb0e3878729cdaf61fb63784a6b0e8db3a46dfcfaac58f45e8fd003`.
- Actual SHA-256 computed with `shasum -a 256` and by the Python scripts: `0cc34444ceb0e3878729cdaf61fb63784a6b0e8db3a46dfcfaac58f45e8fd003` (**matches**).
- Only the sealed file's digest was computed. Its JSON contents were not read, listed, selected, executed, or modified.
- No task ID or `source` metadata references sealed/held-out paths; the validator enforces this. The sealed held-out set remains reserved for the final evaluation.

## Pinned Hashes

From `experiments/configs/phase0-dev-eval.sha256`:

- `experiments/dev_eval/tasks.json`: `2a50109d59256c82f16565e565b591a83c2a8af3db694b8d4593c4b9c7a3a2a7`
- `experiments/configs/phase0-dev-eval.json`: `deaf2a21129d4c8fa03dca5614b67794ef0c6f05942f87db94a92380dc9c4b0d`

Both JSON files are stored in canonical form (sorted keys, 2-space indent, trailing newline).

## Reproduce

```bash
# Verify structure, counts, hashes, seal hash, secret scan
python3 experiments/dev_eval/validate_dev_eval.py

# Deterministic local counts, runtime checks, honest endpoint validation
python3 experiments/dev_eval/run_phase0_local_metrics.py
```

Captured outputs are in `experiments/dev_eval/validation_output.txt` and `experiments/dev_eval/local_metrics_output.txt`; machine-readable local measurements are in `experiments/dev_eval/local_metrics.json`.

## Model Baseline Status: UNAVAILABLE

The deterministic local run reports `model_baseline.status = "UNAVAILABLE"` because the required OpenAI-compatible endpoint variables are unset:

- `GKH_LLM_BASE_URL`
- `GKH_LLM_API_KEY`
- `GKH_LLM_MODEL`

No model baseline scores exist yet and none are fabricated. Once configured, `run_phase0_local_metrics.py` checks presence without printing secret values and probes `GET {GKH_LLM_BASE_URL}/models`; only a healthy endpoint yields `AVAILABLE`. Pending LLM-dependent baseline measurements (all defined in `phase0-dev-eval.json`'s metrics schema) are: task success, wrong-claim rate, abstention accuracy, tokens-to-correct, wall-time-to-correct, cost, turns/tool calls/receipts, and terminal diagnostics/reliability counts. The validated local Python 3.9.6, Node v26.12.0, and `grounded-kernel/.venv` Python are available for fixture verification once an endpoint is provided.
