# Phase 3 paired evaluation — deferred scaffold

**Status: DEFERRED_NO_ENDPOINT.** No model endpoint/model is configured, no
model/network calls are made by this harness, and no baseline, scores, tokens,
latency, or cost values are fabricated. Python remains the default code mode
and no JS adoption decision can be made without the live paired run.

Normative design: `phase3/eval/EVAL_PLAN.md` (read-only for implementers).
This README only documents the scaffold commands.

## Deterministic commands (safe offline)

```bash
# Endpoint/deferred status + frozen prompt parity (writes phase3/eval/last_run.json)
/usr/bin/python3 phase3/eval/eval_driver.py --status

# Prompt size/parity measurement (heuristic ceil(chars/4); real model tokenizer
# is UNAVAILABLE until an endpoint/model tokenizer exists)
/usr/bin/python3 phase3/eval/prompt_parity.py
/usr/bin/python3 phase3/eval/test_prompt_parity.py -v

# Deterministic dry-run: task selection + prompt measurements + valid Phase 0
# manifest under phase3/eval/runs/<run_id>/; model_calls=0, no ledger write,
# metrics are deterministic counts only (no fabricated eval numbers).
/usr/bin/python3 phase3/eval/eval_driver.py --dry-run
```

`--dry-run` uses `experiments/tools/run_manifest.py create-manifest` with
`status: skipped`, `model_id: unavailable-no-endpoint`, endpoint empty,
`verdict/failure_classification: DEFERRED_NO_ENDPOINT`, and only deterministic
prompt/selection metrics. It validates the manifest and does not touch
`experiments/results.tsv`.

## Live run (requires a configured endpoint; not executed here)

```bash
# Endpoint/model comes from GKH_LLM_BASE_URL, GKH_LLM_API_KEY, GKH_LLM_MODEL
# (or an explicit reviewed config at experiments/configs/phase3-eval-<model>.json).
# Secrets are never written to artifacts/manifests.
/usr/bin/python3 phase3/eval/eval_driver.py --run
```

In this deferred environment `--run` records `DEFERRED_NO_ENDPOINT` and exits 3
without a network call. Live model/network execution is deliberately refused by
this offline task; run the reviewed live loop in the evaluation environment.
Do not write a `results.tsv` row or adoption decision until real runs exist.

## Files

- `prompt_template.md` — one shared template with a single `{{LANGUAGE}}` block;
  verb table/guidance are byte-identical between conditions.
- `prompts.py` — frozen language blocks, task selection (`phase0-dev-eval`
  SHA-256 pinned), prompt measurement/parity.
- `prompt_parity.json` / `.md` — measured heuristic token/size parity.
- `metrics.py` + `metrics.schema.json` — per-(model, condition, task) metrics
  row validation, paired deltas, fixed-seed paired bootstrap CIs (10,000
  resamples) for the preregistered G3 rules.
- `eval_driver.py` — status, offline dry-run, manifest integration; live
  execution refused while deferred.
- `configs/` — deferred eval config and frozen prompt config.
- `runs/<run_id>/` — immutable dry-run artifacts/manifests.

## Security caveats (must accompany any eval report)

Node `vm` is not a security boundary; the Node permission model is
process-level defense-in-depth. Python restricted globals/AST checks are not OS
containment: the Python runner is not OS-sandboxed and Python code runs with
the runner user's OS privileges. Both conditions share the host broker,
whitelist, budgets/timeouts/output caps, receipts, and extraction rules; all
kernel effects are host-brokered, but kernel effects are not a sandbox for
direct interpreter escapes.
