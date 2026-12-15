# Configuration

`config/default.json` is the single machine-readable description of the
workspace: pinned runtimes, canonical test and per-phase commands, expected
conformance counts, offline/security policy, artifact/report locations, and
the honest LLM-evaluation status.

`config/default.schema.json` is a JSON Schema (draft 2020-12) that documents
and constrains every field. It is designed to be readable/checkable with the
Python standard library alone; no third-party validator is required to parse
either file.

## Validate

```bash
python3 -m json.tool config/default.json >/dev/null
python3 -m json.tool config/default.schema.json >/dev/null
make config-check
```

`make config-check` checks that both JSON files parse, that required top-level
keys exist, that no absolute/home paths appear, that boolean fields are real
JSON booleans, that the `llm_eval` block stays `DEFERRED_NO_ENDPOINT` with
`model_calls: false`, and that the pin files match the runtime versions in
`default.json`.

## Fields

| Field | Meaning |
| :--- | :--- |
| `schema_version` | Config format version (`"1.0"`). |
| `project` | Repo metadata, oracle submodule name and pinned commit `d147e8fc…`. |
| `workspace` | Root `.`, submodule path `grounded-kernel`, oracle revision and oracle venv interpreter path (all relative). |
| `runtimes` | Pinned Python `3.13` (`.python-version`), Rust `1.99.1` (`rust-toolchain.toml`, rustfmt+clippy), Node `26.12.0` (`.nvmrc`). |
| `commands` | Canonical commands: `test`/`root_tests` (`uv run pytest -v`), `experiments` unittest discovery, `oracle_conformance`, `phase1`, `phase2`, `phase3`, `config_check`. |
| `phases` | Human-readable name, status, report path, and command for Phases 0–3. |
| `conformance` | Expected results per suite: Phase 0 golden/oracle/experiments `19/19`; Phase 1 `69 passed, 1 optional skip` out of 70 (`cancel-notification`); Phase 2 `34/34` parity; Phase 3 `58/58`; experiments unit tests `32`. |
| `llm_eval` | `status: DEFERRED_NO_ENDPOINT`, `model_calls: false`, `model_calls_made: 0`, `baseline: null`, `default_code_mode: "python"`, `js_code_mode: "optional_prototype"`, and the env var names an endpoint would use. |
| `security` | Network default-deny/offline, no model calls, no secrets in config/artifacts, submodule must remain clean, sandbox boundaries, default exec allowlist, host-brokered receipts required. |
| `artifacts` | Relative paths for phase reports, contracts, conformance/CI reports, measurements, baseline receipt, runs directory and append-only ledger. |

## LLM evaluation status

**Model evaluation is deferred: `DEFERRED_NO_ENDPOINT`.** No endpoint or model
is configured, no model calls are made by verification/CI, and no LLM
baseline, success, wrong-claim, token, latency or cost numbers exist or may be
fabricated. Phase 3's paired Python-vs-JS evaluation plan
(`phase3/eval/EVAL_PLAN.md`) remains unexecuted, the G3 adoption decision is
deferred, and **Python remains the default code mode**. Any future endpoint
credentials come only from environment variables (`GKH_LLM_BASE_URL`,
`GKH_LLM_API_KEY`, `GKH_LLM_MODEL`), never from this file.

## Conventions

- All filesystem paths are relative to the repository root and POSIX-style.
- Boolean policy flags are real JSON booleans, not strings.
- Keep `default.json` and `default.schema.json` in sync; update both when
  commands, pins, or expected counts change.
