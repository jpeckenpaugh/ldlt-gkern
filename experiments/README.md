# Experiments: Measurement & MLOps Harness

Lightweight, dependency-free (Python 3.9+ stdlib only) run recording for GKH experiments. Tooling lives in `experiments/tools/run_manifest.py`; the JSON Schema is `experiments/manifest.schema.json`.

## Directory layout

```
experiments/
  README.md                  this guide
  manifest.schema.json       draft 2020-12 schema for run manifests (documentation/CI; runtime validates manually)
  results.tsv                append-only summary ledger (header only until real runs are recorded)
  configs/                   versioned experiment configs (JSON)
  runs/                      immutable per-run manifests and artifacts, e.g. runs/<run_id>/...
  tools/run_manifest.py      hashing, manifest create/validate, artifact capture, ledger CLI
  tests/test_run_manifest.py stdlib unittest suite
  conformance/, dev_eval/    owned by other Phase 0 work
  PHASE0_BASELINE.md ...     owned by other Phase 0 work
```

Do not edit or delete an existing manifest or existing ledger rows. Each run gets a new `run_id` and a new manifest path (for example `experiments/runs/<run_id>/manifest.json`, with raw artifacts alongside or referenced externally).

## Run manifest workflow

1. Put the experiment config in `experiments/configs/<name>.json`.
2. Keep raw artifacts (transcripts, receipts, metrics JSON) in a per-run directory, e.g. `experiments/runs/<run_id>/artifacts/`.
3. Create the manifest, validate it implicitly, and append the summary ledger row atomically-enough in one command:

```bash
/usr/bin/python3 experiments/tools/run_manifest.py create-manifest \
  --run-id phase0-baseline-run1 \
  --experiment-id phase0-baseline \
  --phase phase0 \
  --track baseline \
  --status success \
  --config experiments/configs/phase0-dev-eval.json \
  --eval-set-id phase0-dev-eval \
  --eval-set-path experiments/dev_eval/tasks.json \
  --model-id local-model \
  --endpoint-base-url http://127.0.0.1:8080/v1 \
  --decoding-params-json '{"temperature": 0, "max_tokens": 512}' \
  --prompt-config-path experiments/configs/prompt-budget.json \
  --permission-policy-json '{"profile": "host-enforced", "allow_network": false}' \
  --sandbox-json '{"profile": "host-subprocess", "timeout_s": 30}' \
  --metrics-json '{"task_success_rate": 0.0, "wrong_claim_rate": 0.0, "tokens": {"input": 0, "output": 0}, "wall_time_s": 0.0, "cost_usd": 0.0}' \
  --diagnostics-json '{"exit_code": 0}' \
  --verdict pass \
  --artifacts experiments/runs/phase0-baseline-run1/artifacts \
  --notes "baseline local run" \
  --out experiments/runs/phase0-baseline-run1/manifest.json \
  --ledger experiments/results.tsv
```

Notes on this command:

- `--eval-set-sha256 <hex>` may be used instead of `--eval-set-path <file>`; exactly one is required.
- `--config` and all `*-json` options accept a JSON string or `@path/to/file.json`; `--*-file` variants are also accepted for metrics/decoding/permissions/sandbox/diagnostics. `--prompt-config-path` is a JSON file; without a prompt config, `prompt_config.sha256` defaults to the canonical config hash with `source: "config"`.
- `--artifact-source SOURCE[=PREFIX]` is repeatable and adds individual files or directory trees, namespaced under an optional relative POSIX prefix (files become `<PREFIX>/<basename>`, directories keep relative paths under the prefix). It can be combined with `--artifacts DIR`. For example `--artifact-source experiments/conformance/last_run.json=experiments/conformance`. Do not point artifact sources at the output manifest itself.
- `--parent-repo` defaults to `.` and `--submodule-path` defaults to `grounded-kernel`. Missing/uninitialized submodules and non-git directories are recorded honestly as `available: false` with `sha: null`, `dirty: null`, and an `error` reason. A dirty repo records `dirty: true` and `status_count`; it is never silently reported as clean.
- `--endpoint-base-url` may be empty when no model is configured. Otherwise it must be `http(s)://host[:port][/base]` without userinfo/credentials, query, or fragment.
- Re-running against an existing `--out` fails (immutability); pick a new `run_id`/path.

Validate later (CI or spot checks):

```bash
/usr/bin/python3 experiments/tools/run_manifest.py validate-manifest \
  experiments/runs/phase0-baseline-run1/manifest.json
/usr/bin/python3 experiments/tools/run_manifest.py validate-ledger experiments/results.tsv
```

Record a manifest that was created earlier (without `--ledger`):

```bash
/usr/bin/python3 experiments/tools/run_manifest.py append-result \
  --manifest experiments/runs/phase0-baseline-run1/manifest.json \
  --manifest-display-path experiments/runs/phase0-baseline-run1/manifest.json \
  --ledger experiments/results.tsv \
  --verdict pass --notes "reviewed"
```

Other CLI helpers:

```bash
/usr/bin/python3 experiments/tools/run_manifest.py hash-config experiments/configs/foo.json
/usr/bin/python3 experiments/tools/run_manifest.py hash-file path/to/file
/usr/bin/python3 experiments/tools/run_manifest.py hash-tree experiments/runs/<run_id>/artifacts
/usr/bin/python3 experiments/tools/run_manifest.py capture-artifacts <dir> [--out artifacts.json]
/usr/bin/python3 experiments/tools/run_manifest.py git-info --repo . --submodule grounded-kernel
/usr/bin/python3 experiments/tools/run_manifest.py init-ledger experiments/results.tsv
/usr/bin/python3 experiments/tools/run_manifest.py --help
```

Every subcommand exits non-zero on validation/IO failure and prints secret-redacted errors to stderr.

## Config and artifact hashing

- All file hashes are SHA-256 lowercase hex over raw bytes.
- Config files are hashed two ways:
  - `config.sha256`: raw file bytes;
  - `config.canonical_sha256`: canonical JSON encoding (sorted object keys, compact separators, UTF-8, `allow_nan=False`, non-finite numbers and duplicate object keys rejected). Key order and whitespace do not affect the canonical hash; values do.
- `capture-artifacts DIR` walks `DIR` without following symlinks, sorts by relative POSIX path, and records `{path, type: "file"|"symlink", size, sha256}` (symlinks also record `target` and hash the target string bytes). Path traversal is rejected at validation time.
- `hash-tree DIR` is a deterministic aggregate: `sha256` over concatenated lines `"<type>\0<relpath>\0<size>\0<sha256>\n"` for all captured entries in sorted path order. Identical file trees hash identically regardless of directory creation order. Empty directories are not represented.
- `create-manifest --artifacts DIR` embeds the same artifact entries into `manifest.artifacts`.
- Timestamps are UTC ISO-8601 ending in `Z`.

## `results.tsv` columns

Fixed, deterministic header (enforced; tabs separate columns; no blank lines; file must end in a newline):

| column | source |
| :--- | :--- |
| `run_id` | manifest `run_id` (unique in ledger; `[A-Za-z0-9][A-Za-z0-9._-]*`) |
| `timestamp_utc` | manifest `timestamps.end_utc` |
| `phase` | manifest `phase` |
| `experiment_id` | manifest `experiment_id` |
| `commit` | parent git SHA, or `unavailable` |
| `submodule_commit` | grounded-kernel SHA, or `unavailable` |
| `config_hash` | manifest `config.canonical_sha256` |
| `eval_set_sha256` | manifest `eval.sha256` |
| `model_id` | manifest `model.model_id` |
| `status` | `success`, `failure`, `error`, `timeout`, `cancelled`, `skipped` |
| `task_success_rate` | `metrics.task_success_rate` |
| `wrong_claim_rate` | `metrics.wrong_claim_rate` |
| `abstention_correctness` | `metrics.abstention_correctness` |
| `tokens_total` | `metrics.tokens_total`, else `metrics.tokens.total`, else `tokens.input + tokens.output`, else `total_tokens`/`tokens` numeric |
| `wall_time_s` | `metrics.wall_time_s`, else `metrics.wall_time_ms / 1000` |
| `cost_usd` | `metrics.cost_usd` |
| `verdict` | `--verdict` override or manifest `outcome.verdict` |
| `manifest_path` | manifest path string recorded in the ledger |
| `manifest_sha256` | SHA-256 of the written manifest file bytes |
| `notes` | run notes; tabs/newlines normalized to spaces |

The ledger is append-only: `append-result`/`create-manifest --ledger` never rewrites existing bytes, rejects a mismatched header, malformed column counts, blank lines, missing trailing newline, duplicate `run_id`, control characters in non-note cells, and secret-like content. The header is created automatically by `init-ledger` or the first append; `init-ledger` on an existing valid ledger is a no-op and refuses invalid files without modifying them.

## Recorded Phase 0 baseline run

The first real record is `run_id: phase0-baseline-record`:

- Manifest: `experiments/runs/phase0-baseline/manifest.json` (SHA-256 `7ad1f508c4acda7fd290e08f2542d619a071427421f44a9762a6b15223d08d90`), created with `create-manifest` and validated with `validate-manifest`.
- Config: `experiments/configs/phase0-baseline.json` (canonical hash `d1a76ff7c56a9d811183e2bf9e4d1eb498ad5046415ac71c7e0f9f323ceaaf78`); eval set `phase0-dev-eval` at `experiments/dev_eval/tasks.json` (SHA-256 `2a50109d59256c82f16565e565b591a83c2a8af3db694b8d4593c4b9c7a3a2a7`).
- Status: `failure` with verdict `ENVIRONMENT_BLOCKED` — the full oracle unittest suite failed with 9 failures/104 errors/120 skipped (938 ran) due to environment-only causes (missing `magellan`/`atheneum`/`~/.magellan`, `python` shim absent from PATH, macOS bash 3.2 lacking `mapfile`, `/var` symlink mismatch); lint passed (82 files, 0 violations), conformance 19/19 passed, dev-eval validation 11/11 passed.
- Model baseline: `model_id: unavailable-no-endpoint`, empty endpoint; LLM task-success/wrong-claim/abstention/token/cost columns are intentionally blank. Deterministic measured metrics (unittest counts/lint/conformance/dev-eval task count) and `wall_time_s = 76.0` (baseline capture window 22:20:54Z–22:22:10Z, not LLM latency) are recorded under `metrics` and `outcome.terminal_diagnostics`.
- Artifacts hashed in the manifest: `experiments/runs/phase0-baseline/baseline.json`, the three baseline logs, `experiments/conformance/last_run.{json,txt}`, and `experiments/dev_eval/{local_metrics.json,local_metrics_output.txt,validation_output.txt}`.
- Ledger: one appended data row for `phase0-baseline-record` in `experiments/results.tsv`; git parent dirty flag is honest (`status_count: 1`, untracked `experiments/`), submodule clean at `d147e8fc9b4e7b81fe915636bb87f88753635bd8`.

## Secret handling

- Manifest, artifact metadata, and ledger rows are scanned recursively for secret-like keys (`api_key`, `apiKey`, `password`, `secret`, `*_token`, `authorization`, `bearer`, `credential`, `private_key`, `cookie`, etc.) and secret-like values (OpenAI/GitHub/Slack/Google/AWS-style tokens, private-key blocks, `Bearer ...`, JWTs, `password=...` assignments, URLs with userinfo).
- Metric/config keys such as `tokens_total`, `input_tokens`, `max_tokens`, `token_count`, and `token_budget` are allowed.
- Violations reject the write and report only the JSON path and pattern name — never the secret value. Do not put credentials in configs, endpoint URLs, diagnostics, or notes. Artifact file *contents* are hashed, not secret-scanned; keep secrets out of artifact trees.
- Validation error messages are redacted; the CLI never echoes secret-like input values.

## How other phases should record runs

1. Keep each experiment config under `experiments/configs/` and reference it with `--config` so the raw and canonical hashes are recorded.
2. Write raw outputs under `experiments/runs/<run_id>/artifacts/`, then pass `--artifacts` (or record external URIs in diagnostics/metrics; embed hashes for local artifacts).
3. Use a unique `run_id` per execution and pass `--phase`, `--experiment-id`, `--track`, and honest `--status`. Never record `success` for failed/partial runs; classify failures via `--failure-classification`/`--verdict` and terminal diagnostics.
4. Record eval task-set ID and hash via `--eval-set-path` or `--eval-set-sha256`; do not tune on the sealed held-out set.
5. Include model/endpoint/decoding params, prompt/budget hashes, adapter/runtime identifiers, permission policy, and sandbox config. Record costs, tokens, wall time, wrong-claim/abstention, and reliability counters in `--metrics-json`.
6. Append the ledger row via `--ledger experiments/results.tsv` in the same invocation, then validate with `validate-manifest` and `validate-ledger` in CI.
7. Manifests and ledger rows are immutable: if a run needs correction, create a new run with a new `run_id` and explain the supersession in notes/verdict rather than editing history.

## Tool tests

```bash
/usr/bin/python3 -m unittest discover -s experiments/tests -v
```

## Limitations

- Runtime validation is implemented in `run_manifest.py` (no third-party `jsonschema` dependency); `manifest.schema.json` mirrors it for editors/CI and is not loaded at runtime.
- Only JSON config files can be hashed canonically (not YAML/TOML). Canonical JSON distinguishes `1` from `1.0` and normalizes nothing beyond key ordering/formatting.
- Ledger single-writer safety uses POSIX advisory `flock` where available; there is no cross-machine locking.
- Artifact capture hashes local files/symlinks only; there is no artifact upload/store. Symlinked directories are recorded as symlink entries and not traversed.
- Secret scanning is pattern/key based, not full entropy detection, and does not inspect the contents of artifact files.
- Git dirty state includes untracked files (`status --porcelain --untracked-files=normal`); submodule detection never walks up into the parent repository if the submodule is uninitialized.
