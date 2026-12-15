# Phase 2 Measurements

Generated: `2026-12-15T01:13:23.226120+00:00`

All numbers below were produced by `phase2/measurements/collect_measurements.py`
on this host from real commands; any item marked `pending` was not measured
(reason included); all other values are actual measurements, not fabricated.


## Environment

| Field | Value |
| :--- | :--- |
| os | macOS-27.0.1-arm64-arm-64bit |
| kernel_release | 27.0.0 |
| arch | arm64 |
| cpu_model | Apple M4 |
| rustc | rustc 1.99.1 (58cf8f9c3 2026-10-13) |
| cargo | cargo 1.99.1 (5f94df478 2026-08-27) |
| git | git version 2.54.0 (Apple Git-157) |
| python_system | Python 3.9.6 |
| python_oracle | Python 3.15.0 |
| python_oracle_executable | /Users/jarad/git/ldlt-gkern/grounded-kernel/.venv/bin/python |
| sqlite_version_oracle | 3.53.1 |
| sqlite_version_system_python | 3.54.0 |

## Oracle integrity (submodule + conformance)

- Submodule expected HEAD: `d147e8fc9b4e7b81fe915636bb87f88753635bd8`
- Before: HEAD `d147e8fc9b4e7b81fe915636bb87f88753635bd8` clean=True conformance=`SUMMARY total=19 passed=19 failed=0 skipped=0` exit=0
- After: HEAD `d147e8fc9b4e7b81fe915636bb87f88753635bd8` clean=True conformance=`SUMMARY total=19 passed=19 failed=0 skipped=0` exit=0
- Receipt: `phase2/measurements/oracle_receipt.json`

## Startup

- Rust binary present: `True` (`/Users/jarad/git/ldlt-gkern/phase2/core-rs/target/debug/gkh-core-rs`)
- Spawn baseline `/usr/bin/true` median: 3.031 ms
- Oracle Python `-c pass` baseline median: 15.512 ms

| Measurement | median ms | min ms | max ms | runs |
| :--- | ---: | ---: | ---: | --- |
| oracle_runner empty verb_status scenario | 85.742 | 83.83 | 93.035 | 5 |
| gkh-core-rs --version | 2.816 | 2.646 | 5.519 | 5 |
| gkh-core-rs run-scenario empty verb_status | 26.187 | 23.47 | 30.388 | 5 |

- Oracle empty scenario median minus bare Python `-c pass` baseline: 70.23 ms (import cost included; raw diff vs `/usr/bin/true`: 82.711 ms)
- Rust empty scenario median minus `/usr/bin/true` spawn baseline: 23.156 ms

## Memory (peak RSS, representative mixed scenario)

- oracle: 36.016 MB (37765120 bytes), wall 290.216 ms, exit 0
- rust: 33.047 MB (34652160 bytes), wall 291.999 ms, exit 0
- Sidecar RSS reference (bridge EVAL, phase2/bridge/eval_measurements.json): {"sidecar_median_sampled": 32.67, "sidecar_max_sampled": 32.67, "rust_core": null, "note": "ps -o rss= sampled after each of 50 warm invokes; Rust core RSS not measured here (core-rs owned by another implementer)."}

## Sidecar

- Reference measurements: `phase2/bridge/eval_measurements.json` (measured by bridge EVAL subagent using real plugin_host via test host (no Rust core process))
  - cold start median: `48.103` ms
  - warm git_log 50 calls: median 9.618 ms, avg 9.954 ms/call, total 497.702 ms
  - payload bytes: `{"manifest_gitops_req": 401, "manifest_gitops_resp": 559, "invoke_git_log_req": 487, "host_exec_req": 287, "host_exec_resp": 461, "invoke_git_log_resp": 707, "invoke_ci_req": 505, "invoke_ci_resp": 938}`
  - Rust core peak RSS measured in this collection: 33.047 MB

- Rust-driven cold manifest scenario: 123.974 ms (exit 0)
- Rust-driven warm 50 git_log scenario: 709.013 ms total, 14.18 ms/call (exit 0)

## Token economy

- Source: oracle output for plugin_listing_manifest_parity (actual)
- `verb_list_plugins(budget=5000)`: token_estimate=345, count=13, listing default_json bytes=1356, listing estimate=339 tokens
- `verb_status(budget=5000)` plugins field estimate: 339 tokens
- Selected-three listing subset (gitops, repomap, ci): 72 tokens

| Plugin | manifest tokens | verbs tokens | verb count |
| :--- | ---: | ---: | ---: |
| ci | 21 | 25 | 1 |
| gitops | 23 | 88 | 4 |
| repomap | 32 | 69 | 2 |
- Note: status/list_plugins use the at-rest registry and do not spawn the sidecar

## Parity metrics

| Metric | Value |
| :--- | ---: |
| scenario_files | 34 |
| oracle_selfcheck_passed | 34 |
| operations_executed_oracle | 229 |
| operations_returning_expected_errors | 21 |
| scenarios_with_expected_error_ops | 9 |
| sealed_receipts_verified_by_normalizer | 59 |
| ledger_diagnostic_scenarios | 4 |
| normalized_diff_points_per_side | 6553 |

- Accepted-deviation placeholders observed in normalized oracle outputs: `<DURATION>`=59, `<ENTRY_HASH>`=22, `<EPOCH_MS>`=9, `<JSON_ERROR>`=2, `<OS_ERROR>`=4, `<SHA256>`=60, `<TIMESTAMP>`=333, `<TMP>`=439
- Differential last run: `{"source": "phase2/parity/reports/last_run.json", "generated_at": "2026-12-15T01:11:55.160277+00:00", "summary": {"total": 34, "passed": 34, "failed": 0, "harness_errors": 0}}`
- Differential divergences found+fixed across Rust implementers are not instrumented centrally; last_run summary is reported when present.

## Rust test counts

- `cargo test --locked --offline`: exit 0, passed 70, failed 0, elapsed 7705.16 ms
- Rust source files present: 14, Rust LOC: 10110, oracle package Python LOC: 27155
- Rust test functions in tests/: 70 across 8 files; inline #[test] count: 0

## Failure modes exercised by scenarios

- missing executable (C04 receipts_run_missing_exec, C21 verb_exec missing exe)
- timeout/process-group kill + TIMEOUT marker (C03, C21)
- corrupt/tampered/sequence-gap/linkage ledger journals (C13-C15)
- audit FAIL / INCONCLUSIVE / claim failure / banned-pattern hits (C25-C28, C35)
- plugin unknown plugin/verb errors and budget truncation (C29, C31)
- plugin honest unavailable on non-git / missing repo path (C34)
- context negative errors and rejected-thread isolation (C08, C10)
- read saturation/cache/LRU and containment/symlink refusals (C18, C19)
- bridge policy denials/quarantine/lifecycle are asserted in Rust bridge tests (G-11/D-04), not parity scenarios

## Notes / limitations

- All feasible Rust measurements were collected with phase2/core-rs/target/debug/gkh-core-rs; any remaining pending fields carry an explicit reason in the JSON.
- C16 (ledger_atheneum_stub) is a documented Phase 2 stretch case (README gap G-07) and is intentionally not in phase2/parity/scenarios; see phase2/parity/stretch/README.md.
- Oracle scenarios are differential-pinned; C24's literal three same-span reads trigger hot-cache/saturation semantics in the oracle (documented in report notes), and C21 op7 has no shrinkable field at budget 1 so the oracle returns truncated=false.
- C28 invalid scan_scope/claims validation cannot be a valid scenario because scenario.schema.json restricts scan_scope to diff/repo and claims to typed objects; covered by Rust unit tests per CASES.
- Full grounded-kernel Python unittest suite contains host/fixture-dependent tests (e.g. missing local magellan DB) that fail independently of Phase 2; CI runs verified standalone relevant modules plus 19/19 conformance.
