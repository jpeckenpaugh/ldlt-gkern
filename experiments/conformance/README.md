# GKH Python Oracle Conformance Corpus

This directory holds real golden fixtures produced by executing the Python
implementation in `grounded-kernel/src` (the behavioral oracle) against local
subprocesses, temporary workspaces, temporary SQLite databases, temporary
ledger journals, the real CLI, and actual plugin modules. No mocks, stubs, or
invented expected values are used.

## Layout

- `runner.py` — stdlib-only runner (uses only Python stdlib plus the oracle
  package). It prepends `grounded-kernel/src` to `sys.path`, executes each
  fixture input in a fresh temp directory, normalizes volatile fields, and
  compares against the JSON expected value.
- `cases/*.json` — one fixture per case: `id`, `category`, `description`,
  `pins`, `input`, `expected`. `expected` was captured by running the oracle
  with `--regenerate`.
- `manifest.json` — machine-readable inventory of cases, categories, oracle
  version, and normalization rules.
- `last_run.txt` / `last_run.json` — final real captured output of the
  verification run in this environment (identical to `determinism_run3.*`).
- `determinism_run1.{txt,json}`, `determinism_run2.{txt,json}`,
  `determinism_run3.{txt,json}` — three consecutive fresh-process verification
  runs captured byte-identically (`SUMMARY total=19 passed=19 failed=0
  skipped=0`, exit 0 each).

## How to verify

From the parent repository root:

```bash
grounded-kernel/.venv/bin/python experiments/conformance/runner.py \
  --json-out experiments/conformance/last_run.json \
  | tee experiments/conformance/last_run.txt
```

Expected result: every case prints `PASS` and the final line is
`SUMMARY total=19 passed=19 failed=0 skipped=0` (exit code 0). Any mismatch
prints the first normalized JSON diff and exits 1.

Optional filter:

```bash
grounded-kernel/.venv/bin/python experiments/conformance/runner.py --filter receipts
```

## How to regenerate expected values (oracle change only)

Only regenerate after intentionally changing the Python oracle and reviewing
the behavioral diff. Expected values must always come from actually running
the Python implementation:

```bash
grounded-kernel/.venv/bin/python experiments/conformance/runner.py --regenerate
# then verify twice to confirm determinism
grounded-kernel/.venv/bin/python experiments/conformance/runner.py
grounded-kernel/.venv/bin/python experiments/conformance/runner.py
```

Do not hand-edit `expected` bodies in the fixture JSON. If a new case is
needed, add its input/handler, run `--regenerate`, inspect the captured output
for honesty (no unexpected exception, no placeholder values), then verify.

## Deterministic normalization

The runner normalizes only volatile fields:

- temporary directory paths -> `<TMP>`;
- ISO-8601 timestamps -> `<TIMESTAMP>` (provenance, receipt `started_at`,
  context-graph `created_at` / `closed_at`, ledger timestamps);
- subprocess receipt `duration_ms` -> `<DURATION>` both in direct receipt cases
  and when embedded in `Response.provenance.commands` (for example `search`
  and `exec` in `kernel_file_verbs`). In-process unsealed receipts keep their
  deterministic constant `duration_ms` (pinned as `1`);
- sealed subprocess receipt `sha256` / `prev_sha256` -> `<SHA256>`, while
  independently recomputing the canonical receipt hash and recording
  `hash_valid` (and `hash_sealed`). Deterministic hash rules are pinned
  exactly in the dedicated receipt/ledger cases;
- in-process kernel receipts are explicitly pinned with empty
  `sha256` / `prev_sha256` (they are not sealed by the oracle today).

Isolation for host-independence:

- each case runs with `GIT_CEILING_DIRECTORIES=<tempdir>` so an ambient parent
  git checkout cannot change `Kernel._git_head` or `gkh status` output;
- CLI help/error subprocesses run with `COLUMNS=80` and `LC_ALL=C` so argparse
  wrapping/localization does not vary by terminal or locale.

Wall-clock-dependent fields that are intentionally measured by the oracle
(timeout elapsed duration, subprocess duration, response assembly time,
SQLite write time, ledger entry time, context-graph timestamps) are never
pinned; behavioral outcomes (exit code, timeout marker, truncation, verdicts,
hash validity) remain genuinely asserted.

`last_run.json` records the exact Python interpreter version, oracle version,
case statuses, and any failures.

## Case coverage map

| Category | Cases | What they pin |
| :--- | :--- | :--- |
| receipts | `receipt_seal_deterministic`, `receipt_run_command_success`, `receipt_run_command_stdin`, `receipt_run_command_failure`, `receipt_run_command_missing_executable`, `receipt_run_command_timeout` | `CommandReceipt` fields/defaults, canonical SHA-256 seal + `prev_sha256` chaining, real subprocess stdout/stderr/exit code/stdin, timeout marker and `-1` return code, missing-executable `KernelError` + shell-syntax hint. |
| responses | `response_envelope_budget`, `response_provenance_contract` | `make_response` provenance/timestamp/token estimate, budget truncation list/string algorithm and `truncation_note`, `truncated` flag, `__str__`, `__repr__`, slice indexing, `Provenance` validation errors, required positional `provenance`. |
| context_graph | `context_graph_archive` | Real temp SQLite archive schema/rows, `open_thread` / add node / edge / `compile_context` full vs L0-pruned / `export_subthread` / `close_thread` summary card / `recall_thread` / `inspect_node` demand paging / rejected subthread isolation / negative lookups. |
| ledger | `ledger_hash_contract`, `ledger_append_verify_journal` | Deterministic `_hash_receipt` and `_compute_entry_hash` exclusions; real local `.gkh/ledger` journal append, receipt store files, >16 KB payload digest form, chain linkage/hash validity, verify PASS, tamper FAIL reason, local-first behavior without atheneum DB. |
| plugins | `plugin_manifest_contract_actual`, `plugin_dynamic_lifecycle` | Reads manifest()/VERBS from the actual `atheneum` plugin and checks parity with the static at-rest registry; lazy handle not loaded until accessed; honest unavailable payload without atheneum DB; flat owner lookup. Valid dynamic plugin code persisted/executed; contract violation quarantines and raises; syntax error rejected before write; raising verb quarantines handle; re-registration lifts quarantine; quarantine shown in listing. |
| cli | `cli_parse_and_help`, `cli_status_report` | `parse_args` namespaces for status/run/pipeline/registry; real `python -m grounded_kernel.cli --help` subcommand set/usage; invalid command and `run` missing `--task` exit code 2; `gkh status` report over real temp `results.tsv`, `.stop_evolution`, `.evolution_state.json` and non-git Git Info unavailable. |
| errors | `error_negative_verbs` | `UnknownVerbError` suggestion + valid verb section line count, missing plugin error, read missing file payload, placeholder/empty/missing target patch refusals, empty edit search refusal, absolute path workspace-escape write refusal and no file created. |
| endpoint_llm | `llm_endpoint_config` | Explicit > phase > global env precedence, missing-env `complete` error, local endpoint detection, `GKH_SERVER_N_CTX`, `GKH_TOOL_CALLING` off/on, endpoint route validation/`root_url`, empty `Router` `RouteError` and invalid preference error. No network calls. |
| compaction | `compaction_ccr` | Deterministic observation prune output with head/tail/error lines + CCR pointer, real `.gkh/cache/ccr/<sha>.txt` roundtrip/slice, integrity refusal after corruption, emergency compaction card/drop counts preserving tool_call pairing, input non-mutation, `GKH_PRUNE_TOKENS` disable/build. |
| kernel_verbs | `kernel_file_verbs` | Real `Kernel` read/write/patch/edit/search/exec in temp workspace, numbered read content, overwrite=False refusal, grep-backed matches, bash-backed exec tail payload, in-process unsealed receipts. |

## Notes / honest limits

- All 19 cases run in this environment; no case is skipped. Network-dependent
  behavior (live LLM, daemon HTTP, external atheneum/magellan CLIs) is tested
  only through deterministic config/negative paths or honest unavailable
  payloads; live external service tests belong in integration runs and must
  report SKIP/UNAVAILABLE when services are absent.
- CLI/help text is tested structurally (subcommand set, usage line, marker
  words, exit codes), while status report output is pinned as text with temp
  paths normalized.
- The Rust implementation should be diffed against the same fixtures using the
  same normalization rules; `experiments/PARITY_SURFACE.md` defines which
  outputs must be byte-identical vs structurally equivalent vs accepted
  platform-dependent differences.
