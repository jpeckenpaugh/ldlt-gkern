# Phase 2 Report — Rust Core Parity Vertical Slice + Python Plugin Boundary

**Status:** Complete — G2 gate passed with documented gaps
**Date:** 2026-12-15 UTC
**Oracle revision:** `grounded-kernel` submodule `d147e8fc9b4e7b81fe915636bb87f88753635bd8`
**LLM work:** Deferred by decision; no model calls or LLM-dependent baseline/evals were run in this phase.

---

## 1. Deliverables

| Deliverable | Location |
| :--- | :--- |
| Parity contract + schemas + README | `phase2/PARITY_CONTRACT.md`, `phase2/BRIDGE_PROTOCOL.md`, `phase2/README.md`, `phase2/schemas/*.json` |
| Rust core crate (`gkh-core-rs`) | `phase2/core-rs/` — 14 source files, ~10.1k LOC, offline build |
| Python plugin sidecar bridge | `phase2/bridge/plugin_host.py`, `phase2/bridge/tests/`, `phase2/bridge/EVAL_RESULTS.md` |
| Differential parity harness + scenarios | `phase2/parity/` — 34 scenarios C01–C35 (C16 stretch deferred), oracle runner, normalizer, reports |
| CI + audits | `phase2/ci/check_phase2.sh`, `phase2/ci/last_run.txt`, `phase2/core-rs/scripts/audit_{deps,unsafe}.py`, `phase2/ci/audit_boundary.py` |
| Measurements + complexity | `phase2/measurements/` |
| Gap register + owners | `phase2/README.md §5` |

Implemented Rust slice:

- Python-compatible canonical/default/pretty JSON encoders, error vocabulary, receipts/sealing/command runner, response envelope/budget/truncation.
- Context graph, SQLite thread archive/recall/inspect/export/merge, tiered context compilation via system `libsqlite3` FFI (no SQLite crate).
- Local-first hash-chained verdict ledger append/verify, receipt store, digest threshold and tamper/corruption behavior.
- Kernel session + verbs: `status`, `read`, `write`, `patch`, `edit`, `exec`, `search`, `audit_deliverables`, `ledger_append`, `ledger_verify`.
- Persistent Python plugin sidecar (`gitops`, `repomap`, `ci`) through host-brokered `host.exec`, core-owned receipts/policy/budget/provenance/quarantine.
- Scenario CLI `gkh-core-rs --version` and `run-scenario --input/--output`.

---

## 2. Verification results

### Differential parity

Command:
```bash
/usr/bin/python3 phase2/parity/run_parity.py --all \
  --json-out phase2/parity/reports/parity_report.json \
  --md-out phase2/parity/reports/parity_report.md
```

Result: **34/34 passed, 0 failed, 0 harness errors, 0 divergences**.
- 229 operations executed across 34 scenarios.
- 118 sealed receipt hashes independently validated across both sides, 0 invalid.
- Ledger chain diagnostics match: 32/34 valid chains; the two false are the intentional tamper/corrupt scenarios and both sides agree.
- Initial run exposed a harness-only unequal temp-path-length issue causing 12 false divergences; fixed by equal-length per-side temp roots without weakening normalization/assertions.

### Rust tests and CI

- `cargo test --locked --offline`: **70 passed, 0 failed** across 8 test files (receipts, responses, context graph, ledger, kernel verbs, audit, scenario, plugin bridge).
- `cargo fmt --check`, `cargo clippy --locked --offline --all-targets -- -D warnings`, debug and release builds: pass.
- `bash phase2/ci/check_phase2.sh`: **15/15 gates passed** (`phase2/ci/last_run.txt`):
  fmt, clippy, cargo tests, debug/release build + SQLite link, dependency/license audit, unsafe audit, boundary audit, oracle conformance 19/19 + clean submodule, focused Python regression, bridge tests (25 real-subprocess tests), schema validation, oracle self-check 34/34, parity tests (26), parity harness 34/34, post-gate submodule clean.
- Dependency audit: 33 third-party crates, license/source allowlist checks pass; negative tests reject GPL/missing license/sqlite-crate/git sources.
- Unsafe audit: 26 documented `unsafe` occurrences only (`sqlite.rs` SQLite FFI, `receipts.rs` and `bridge.rs` process-group `libc::kill`), all with SAFETY comments; unexpected unsafe rejected.

### Python oracle non-regression

- `grounded-kernel` submodule untouched and clean at `d147e8f`.
- Phase 0 conformance runner: **19/19 passed, 0 failed, 0 skipped** before and after.
- Full Python unittest suite: 938 tests, 705 passed derived, 9 failures, 104 errors, 119 skipped. Failures/errors match the Phase 0 environment-blocked baseline (missing `magellan`/`atheneum` DB/CLI, python shim, macOS bash 3.2 `mapfile`, `/var` symlink path); no new failure/error classes. The one-skip difference (119 vs 120) is environment/network-availability dependent.

### Measurements

Recorded in `phase2/measurements/MEASUREMENTS.md`, `phase2-metrics.json`, `COMPLEXITY.md`:

- Rust empty `verb_status` scenario median **26.19 ms** vs Python oracle **85.74 ms**; `gkh-core-rs --version` median **2.82 ms**.
- Peak RSS on mixed vertical slice: Rust **33.05 MB** vs oracle **36.02 MB**.
- Plugin sidecar cold manifest ~**123.97 ms** through Rust core; warm 50× `git_log` ~**14.18 ms/call**; sidecar itself ~48 ms cold, ~9.6–12.6 ms warm, ~32.7 MB RSS.
- Token economy: at-rest 13-plugin listing 339 tokens; selected three plugins 72 tokens; full plugin listing verb 345 tokens.
- Migration complexity: Rust core ~10,110 LOC / 14 files for the slice; Python oracle package ~27,155 LOC; remaining gaps enumerated in README §5.

---

## 3. Accepted deviations and gaps

- **C16 `ledger_atheneum_stub`** is documented Phase 2 stretch (gap G-07) because atheneum `memory-store` receipt argv embeds volatile chain hashes; absent-atheneum local-first parity is fully tested in C13–C15.
- **Bridge policy is stricter than the Python oracle** (workspace containment, executable allowlist, no env override, frame/timeout limits): in-scope parity scenarios stay within policy; denial/quarantine/crash behavior is covered by Rust bridge tests as accepted deviation D-04/G-11.
- **Remaining out-of-slice surfaces** are explicitly owned in `phase2/README.md §5`: driver/MechanicalTaskLedger (G-01), LLM endpoints/context pager/compaction (G-02), dynamic plugin code execution (G-03), remaining ~57 verbs (G-04), daemon/remote (G-05), full CLI/pipeline/queue/qa (G-06), live external CLIs incl. present-atheneum ledger (G-07), guards/worktree/events (G-08), non-POSIX/Windows (G-10), dynamic plugin lifecycle (G-12), and float-exponent formatting edge cases (G-09).
- Scenario fixture notes: C24 literal ops trigger oracle hot-cache/saturation semantics (differential pins oracle); C21 op7 has no shrinkable field at budget 1; invalid `scan_scope` validation is covered by Rust unit tests due schema restriction.

---

## 4. G2 gate assessment

1. **Golden fixtures pass agreed equivalence on slice** — **met**: 34/34 parity, all seals valid, zero normalized divergences.
2. **Existing Python plugin compatibility demonstrated through bridge** — **met**: real unmodified `gitops`, `repomap`, `ci` modules run through persistent sidecar with host-brokered commands/receipts; bridge tests pass.
3. **No regression in full Python suite** — **met with documented environment baseline**: submodule clean, conformance 19/19, full suite matches Phase 0 environment-blocked counts with no new failure classes.
4. **CI enforces Rust quality gates** — **met**: 15/15 gates pass in one reproducible offline script, including dependency/license/unsafe/boundary audits.
5. **Parity gaps enumerated with owners** — **met**: README §5 register; this report records go/no-go.
6. **Measurements recorded** — **met**: actual startup, memory, sidecar, test parity and complexity artifacts.

**Decision:** **Pass G2.** Continue the Rust rebuild **module-by-module** in the order of the highest-risk/value remaining gaps, preserving the differential oracle harness and CI gates. Next planned experiment per `plan.md` is Phase 3 (sandboxed JavaScript/TypeScript code-mode prototype/evals); LLM-dependent evaluation stays deferred until non-model readiness is complete, so Phase 3 work should begin with runtime/protocol/prototype work and defer paired model evals.
