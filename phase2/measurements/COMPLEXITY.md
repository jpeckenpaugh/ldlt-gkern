# Phase 2 Migration Complexity

Generated: `2026-12-15T01:13:23.226120+00:00`

LOC counts are actual file line counts at collection time; missing Rust files are
reported explicitly. Ratios are `rust_loc / oracle_loc` where both exist. Elapsed
implementer hours and oracle-reading iterations were not instrumented centrally and
are recorded as `null` rather than invented.

| Module | Oracle source(s) | Oracle LOC | Oracle extras LOC | Rust files | Rust LOC | Rust/Oracle | Rust missing | Public API (Py / Rust) | Unsafe occ/lines, FFI fns | Parity cases |
| :--- | :--- | ---: | ---: | :--- | ---: | ---: | :--- | :--- | :--- | :--- |
| json | (none; see note) | n/a | n/a | json.rs | 321 | n/a | - | 0 fn/0 cls / 11 fn/11 items | 0/0, FFI 0 | 8 |
| receipts | grounded-kernel/src/grounded_kernel/receipts.py | 207 | n/a | receipts.rs | 492 | 2.377 | - | 4 fn/1 cls / 11 fn/12 items | 1/1, FFI 0 | 7 |
| responses | grounded-kernel/src/grounded_kernel/responses.py | 215 | n/a | responses.rs | 398 | 1.851 | - | 7 fn/2 cls / 20 fn/23 items | 0/0, FFI 0 | 6 |
| context_graph_sqlite | grounded-kernel/src/grounded_kernel/context_graph.py | 639 | n/a | context_graph.rs, sqlite.rs | 1503 | 2.352 | - | 20 fn/8 cls / 51 fn/61 items | 24/24, FFI 16 | 6 |
| ledger | grounded-kernel/src/grounded_kernel/ledger.py | 409 | n/a | ledger.rs | 666 | 1.628 | - | 3 fn/1 cls / 8 fn/11 items | 0/0, FFI 0 | 5 |
| kernel_verbs | grounded-kernel/src/grounded_kernel/kernel.py | 3125 | n/a | kernel.rs | 1411 | 0.452 | - | 82 fn/1 cls / 27 fn/30 items | 0/0, FFI 0 | 11 |
| audit | grounded-kernel/src/grounded_kernel/audit.py | 540 | n/a | audit.rs | 979 | 1.813 | - | 1 fn/0 cls / 2 fn/2 items | 0/0, FFI 0 | 5 |
| scenario_snapshot | (none; see note) + phase2/parity/oracle_runner.py | n/a | 978 | scenario.rs, main.rs | 2196 | n/a | - | 25 fn/2 cls / 5 fn/6 items | 0/0, FFI 0 | 1 |
| plugins | grounded-kernel/src/grounded_kernel/plugins/__init__.py | 558 | n/a | plugins.rs | 966 | 1.731 | - | 17 fn/3 cls / 28 fn/33 items | 0/0, FFI 0 | 7 |
| bridge | (none; see note) | n/a | n/a | bridge.rs | 1073 | n/a | - | 0 fn/0 cls / 19 fn/31 items | 1/1, FFI 0 | 7 |
| plugin_host.py | (none; see note) + phase2/bridge/plugin_host.py | n/a | 745 | (none) | n/a | n/a | - | 5 fn/5 cls / 0 fn/0 items | 0/0, FFI 0 | 7 |

## Per-module notes

### `json`

- Oracle mapping: Python stdlib json (no dedicated oracle module); canonical/default/pretty call sites in receipts.py, responses.py, ledger.py
- Parity cases touching: C01, C05, C12, C13, C15, C17, C23, C24
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `receipts`

- Parity cases touching: C01, C02, C03, C04, C17, C25, C27
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `responses`

- Parity cases touching: C05, C06, C23, C24, C30, C31
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `context_graph_sqlite`

- Parity cases touching: C07, C08, C09, C10, C11, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `ledger`

- Parity cases touching: C12, C13, C14, C15, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `kernel_verbs`

- Kernel slice functions found: 21; union slice LOC: 768 (full kernel.py LOC: 3125)
- Parity cases touching: C11, C17, C18, C19, C20, C21, C22, C23, C24, C27, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `audit`

- Parity cases touching: C25, C26, C27, C28, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `scenario_snapshot`

- Oracle mapping: No built-in oracle scenario runner; Python reference is phase2/parity/oracle_runner.py implementing PARITY_CONTRACT §3/§4/§6
- Parity cases touching: all 34 scenarios
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `plugins`

- Oracle mapping: Registry/PluginManager/PluginHandle in plugins/__init__.py; in-scope real modules plugins/{gitops,repomap,ci}.py remain unmodified oracle code
- Parity cases touching: C29, C30, C31, C32, C33, C34, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `bridge`

- Oracle mapping: New boundary protocol (BRIDGE_PROTOCOL.md); wraps oracle PluginContext/PluginHandle semantics; no existing Python file is ported 1:1
- Parity cases touching: C29, C30, C31, C32, C33, C34, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

### `plugin_host.py`

- Oracle mapping: New persistent Python sidecar wrapping real unmodified oracle plugin modules via grounded-kernel/src
- Parity cases touching: C29, C30, C31, C32, C33, C34, C35
- Elapsed effort/oracle-reading iterations: not instrumented (null in JSON); divergences found during port: not centrally logged (see differential report when present).

## Unsafe / FFI audit

- Unsafe audit errors: []
- bridge.rs: 1 unsafe occurrence(s) (documented libc::kill)
- receipts.rs: 1 unsafe occurrence(s) (documented libc::kill)
- sqlite.rs: 24 unsafe occurrence(s) (SQLite FFI)
- total unsafe occurrences: 26

## Remaining work and risk estimate

- Oracle package Python files/LOC total: 73 / 27155
- Kernel VERBS registry count: 65 (in-scope core verbs 16, plugin verbs 5); remaining estimated: 44
- Confidence: medium-low: LOC per verb varies widely (some verbs wrap large plugins/daemons)
- Methodology: Extrapolation based on actual oracle package file/LOC counts and VERBS registry size; not a schedule commitment. Dynamic plugin compilation, live atheneum/magellan/mirage/memoria/web/envoy/llmgrep services, LLM endpoints/router, daemon HTTP, CLI formatting, guards/hooks/worktrees and MechanicalTaskLedger remain out-of-slice per README §5 gaps.
- Top risks:
  - G-03 dynamic plugin code execution/sandboxing is a new security design, not a port.
  - G-07 live external CLI/service integrations require host services and fixtures not in the slice.
  - G-09 Python float exponent formatting and wider Unicode/whitespace edge cases may surface in out-of-slice verbs.
