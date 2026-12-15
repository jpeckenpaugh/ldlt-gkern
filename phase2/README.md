# Phase 2 — Rust Core Parity Vertical Slice + Python Plugin Boundary

Goal (plan.md): prove the Rust rebuild can reach 1-to-1 parity on a meaningful
vertical slice of the Python oracle while keeping existing Python plugins
alive through a compatibility boundary.

**Read first (normative):**

- `phase2/PARITY_CONTRACT.md` — scenario/result contract, core module
  semantics, exact hashes/paths/tables/errors, normalization rules, accepted
  deviations.
- `phase2/BRIDGE_PROTOCOL.md` — persistent Python sidecar protocol and broker
  policy.
- `phase2/parity/CASES.md` — parity scenarios to author and pass.
- `phase2/schemas/scenario.schema.json`, `result.schema.json`,
  `plugin-bridge.schema.json`.
- `phase2/bridge/EVAL.md` — embedded CPython vs sidecar evaluation criteria.

Oracle: `grounded-kernel/` submodule at
`d147e8fc9b4e7b81fe915636bb87f88753635bd8`; venv
`grounded-kernel/.venv/bin/python` (Python 3.15). Do not modify
`grounded-kernel` tracked files in Phase 2 work.

---

## 1. Directory layout

Owned by this architecture task (do not edit in implementer work unless
assigned):

```
phase2/
  PARITY_CONTRACT.md
  BRIDGE_PROTOCOL.md
  README.md
  schemas/scenario.schema.json
  schemas/result.schema.json
  schemas/plugin-bridge.schema.json
  parity/CASES.md
  bridge/EVAL.md
```

To be built by implementers:

```
phase2/
  core-rs/
    Cargo.toml                 # package gkh-core-rs; lib gkh_core_rs + bin gkh-core-rs
    Cargo.lock                 # committed, offline-buildable, --locked
    src/
      lib.rs                   # module exports + version constant
      main.rs                  # CLI: --version, run-scenario --input <file> [--output <file>]
      error.rs                 # KernelError/UnknownVerbError/ValueError/TypeError mapping, error_type()
      json.rs                  # canonical/default/pretty Python-compatible JSON, Python repr helpers
      receipts.rs              # CommandReceipt, seal, run_command, parse_tool_json
      responses.rs             # Provenance, Response, make_response, enforce_budget, estimate
      sqlite.rs                # #[link(name="sqlite3")] FFI wrapper (only SQLite unsafe)
      context_graph.rs         # nodes/edges/threads/compile/export/merge/archive/recall/inspect
      ledger.rs                # hash_receipt/hash_entry, journal, receipts store, append/verify
      audit.rs                 # banned scan, test re-execution, claims, verdict
      plugins.rs               # embedded 13-entry registry, handles, listing, quarantine
      bridge.rs                # sidecar spawn/NDJSON JSON-RPC client, host.exec broker
      kernel.rs                # kernel session, status/read/write/patch/edit/exec/search/wrappers
      scenario.rs              # fixture setup, env isolation, op dispatch, snapshot, result JSON
    scripts/
      audit_deps.py            # offline cargo metadata license/dep gate (stdlib)
      audit_unsafe.py          # optional: unsafe block/report check (or shell/rg in CI)
    tests/
      receipts.rs responses.rs context_graph.rs ledger.rs kernel_verbs.rs
      audit.rs plugin_bridge.rs scenario.rs
  bridge/
    plugin_host.py             # persistent NDJSON JSON-RPC sidecar over real grounded_kernel.plugins
  parity/
    scenarios/<case-id>.json   # one file per case in CASES.md
    oracle_runner.py           # stdout/stdin-free CLI: --input --output; uses oracle venv
    normalizer.py              # independent canonical/seal validation + normalization (stdlib)
    run_parity.py              # differential harness/report (stdlib, system python3)
    reports/                   # optional generated report.json/report.md (gitignored or committed per lead)
  measurements/
    COMPLEXITY.md / .json      # migration complexity + runtime metrics (see §7)
```

Ownership hints for parallel implementers (no overlap):

1. **Core primitives implementer:** `error.rs`, `json.rs`, `receipts.rs`,
   `responses.rs`, `sqlite.rs`, `context_graph.rs`, `ledger.rs`.
2. **Kernel/audit/scenario implementer:** `kernel.rs`, `audit.rs`,
   `scenario.rs`, `main.rs` (after primitives land; can start against docs).
3. **Bridge implementer:** `plugins.rs`, `bridge.rs`, `bridge/plugin_host.py`,
   plus Rust bridge tests. Uses `responses.rs`/`receipts.rs` interfaces.
4. **Harness implementer:** `parity/oracle_runner.py`, `normalizer.py`,
   `run_parity.py`, scenario JSON files from CASES.md, reports, CI audit
   script(s) and measurement collection.
5. **Oracle/CI verifier:** runs Python conformance/regression checks, Rust
   quality gates, audits dependency licenses/unsafe/plugin-host, reviews
   divergences and updates gaps/owners. Does not edit architecture docs
   without coordination.

All implementers: keep changes under `phase2/`; do not commit/push/fetch;
do not edit `grounded-kernel/` tracked files.

---

## 2. Rust crate specification (`phase2/core-rs`)

Package/bin: `gkh-core-rs` version `0.1.0`, edition 2021, `rust-version` set
to the host toolchain (record in Cargo.toml), lib `gkh_core_rs`.

### 2.1 Dependencies (offline cache; pin exact versions)

```toml
[dependencies]
serde = { version = "=1.0.230", features = ["derive"] }
serde_json = { version = "=1.0.157", features = ["preserve_order"] }
sha2 = "=0.10.9"
hex = "=0.4.3"
libc = "=0.2.191"
thiserror = "=1.0.69"   # optional; anyhow 1.0.105 also available if desired

[dev-dependencies]
tempfile = "=3.27.0"
```

- **`serde_json` `preserve_order` is mandatory** (indexmap 2.15.0 is in the
  offline cache; `phase1/host-rs/Cargo.lock` shows it resolved offline).
  Object insertion order is observable in payload dumps, ledger digests,
  `Response.__str__`. If offline resolution fails, stop and report; do not
  drop key-order preservation or use a sorted map silently.
- No rusqlite/sqlx. SQLite via `#[link(name = "sqlite3")] extern "C"` in
  `src/sqlite.rs` (system libsqlite3 3.54.0 verified; check `sqlite3_libversion`
  link test). Do not shell out to `sqlite3` CLI in the core.
- No other crates; no network at build/test time. Generate/commit
  `Cargo.lock` and build with `--locked --offline`.
- `unsafe` allowed only in `sqlite.rs` (FFI calls) and the documented
  `libc::kill(-pid, SIGKILL)` process-group teardown calls in `receipts.rs`
  (command timeout) and `bridge.rs` (sidecar failure/shutdown); document
  SAFETY; add `#![deny(unsafe_op_in_unsafe_fn)]` and prefer `process_group(0)`
  over raw pre_exec.

### 2.2 Module responsibilities (exact behavior in PARITY_CONTRACT §5)

- **`json.rs`**: `canonical` (compact sort_keys ensure_ascii for seals/hashes),
  `default_json` (spaces + ensure_ascii for estimates and Python `json.dumps`
  sites), `pretty_json` (indent=2 for `Response.__str__`), Python-compatible
  string escaping, Python `repr` for strings used in teaching errors
  (`'...'`), Python truthiness helper, Python-compatible float formatting for
  in-scope values, `sha256_hex`.
- **`error.rs`**: `KernelError(String)`, `UnknownVerbError(String)` (or
  variant), `ValueError(String)`, `TypeError(String)`, `LedgerJournalCorrupt`,
  and `error_type_name()` returning exactly `"KernelError"`,
  `"UnknownVerbError"`, `"ValueError"`, `"TypeError"` for scenario error
  results.
- **`receipts.rs`**: `CommandReceipt` struct with the 11 fields; `to_dict`
  order exact; `seal(prev)`; `run_command(argv, cwd, timeout, env, input_text)`
  with pipes, process group, timeout SIGKILL/marker, missing-executable
  `KernelError`, other OSError unsealed receipt; `parse_tool_json` scanning
  `{`/`[`.
- **`responses.rs`**: constants `ESTIMATE_METHOD`; `Provenance` validation and
  `to_dict`; `Response` with `ok`, `to_dict`, `repr_string`, `str_string`,
  slice; `estimate`; `enforce_budget` exact list/string shrinking;
  `make_response` constructing provenance timestamp now.
- **`sqlite.rs`**: minimal safe wrapper: `open`, `exec_batch`, `prepare`,
  `bind_text`, `step`, `column_text`, `finalize`, `last_error`; thread usage
  single-threaded within session; no SQL injection (static SQL + binds).
- **`context_graph.rs`**: `ThreadStatus`; `ContextNode` + `estimated_tokens` +
  `to_l0_card`; `ContextEdge`; `Thread` + `to_summary_card`; `ContextGraph`
  all in-scope methods and SQLite archive/load exact DDL/rows; JSON payload
  strings via `default_json`. `MechanicalTaskLedger` intentionally omitted
  (G-01).
- **`ledger.rs`**: hash functions; fetch chain local-first + atheneum CLI call
  shape; append (receipt store files, digest >16000 chars, journal line,
  absent-DB local-first response, atheneum store/error branches); verify
  (corrupt, absent, inconclusive, sequence/prev/hash failures, PASS);
  response construction via kernel `make_response`.
- **`audit.rs`**: source discovery, marker/Rust scans, git changed-file
  receipts, test re-execution branches (Cargo/pyproject/uv stub/missing build),
  claims, verdict/failures/payload exact. Called by `kernel.rs`.
- **`kernel.rs`**: `Kernel` session fields (`cwd`, `project`, `session_id`,
  `atheneum_db`, `db=None`, `timeout=60`, `gate_timeout=900`, `git_head`,
  `context_graph`, read/search counts, read cache, hot LRU cache max 8,
  read_first_turn, plugin manager, bridge); construction computes git_head via
  `run_command(["git","rev-parse","HEAD"], cwd, 10)`; `VERB_NAMES` 65 ordered;
  methods per PARITY_CONTRACT §5.5.
- **`plugins.rs`**: embedded registry (13 entries, exact purpose and verb
  usage strings; at-rest listing; sorted); `PluginHandle` state
  loaded/quarantined; listing format; unknown plugin/verb `UnknownVerbError`
  message builders; quarantine refusal payload builder + `make_response`
  integration; `plugin_manifest` merge; `plugin_invoke` orchestration calling
  `bridge.rs`.
- **`bridge.rs`**: lazy sidecar spawn, NDJSON JSON-RPC 2.0 bidirectional loop,
  `list_plugins`, `manifest`, `invoke`, `shutdown`, `host.exec` policy and
  receipt issuance, invocation deadline/process-group kill, malformed/frame
  handling, quarantine mapping. No `tokio`/async.
- **`scenario.rs`**: scenario parsing/validation (id uniqueness of op ids
  optional; schema shape), fixture setup in isolated `<TMP>`, env construction,
  session construction, op dispatch with per-op exception capture, projections
  for ContextGraph returns, result construction matching
  `result.schema.json`, snapshot (workspace files, SQLite archive logical
  dump, ledger artifacts, home files, temp files, git head).
- **`main.rs`**: `gkh-core-rs --version`; `gkh-core-rs run-scenario --input
  <path> [--output <path>]` (exit 0 complete, 2 harness error); maybe
  `gkh-core-rs selftest` not required.

### 2.3 CLI / library test expectations

- Unit tests for every exact string/hash fixture (seal with non-ASCII, budget
  markers/tie-break/floor, compile full/pruned/tier math, SQLite DDL rows,
  ledger digest boundary 16000 vs 16001, tamper reasons, read cache/saturation,
  write containment/symlink, audit branches, canonical JSON escaping, build
  without sqlite crate).
- Integration test `tests/scenario.rs` executes representative scenario JSON
  against the library/CLI in temp dirs (including timeout process-group kill
  with no orphan, fixture isolation no real HOME access).
- Bridge tests as listed in BRIDGE_PROTOCOL §8.

---

## 3. Build, test, and offline commands

From repo root unless noted:

```bash
# Oracle sanity (must stay 19/19; submodule untouched)
git -C grounded-kernel rev-parse HEAD
git -C grounded-kernel status --porcelain
grounded-kernel/.venv/bin/python experiments/conformance/runner.py

# Rust offline build/test
cd phase2/core-rs
cargo fmt --check
cargo clippy --locked --offline --all-targets -- -D warnings
cargo test --locked --offline
cargo build --locked --offline
cargo build --release --locked --offline

# Dependency/license audit (stdlib Python, offline cargo metadata)
python3 scripts/audit_deps.py        # implementer-provided, see §4

# Parity
cd ../..
python3 phase2/parity/run_parity.py --all \
  --json-out phase2/parity/reports/last_run.json \
  --md-out phase2/parity/reports/last_run.md
# single case:
python3 phase2/parity/run_parity.py --scenario phase2/parity/scenarios/receipts_seal_chain.json
# direct runners (for debugging):
grounded-kernel/.venv/bin/python phase2/parity/oracle_runner.py \
  --input phase2/parity/scenarios/<id>.json --output /tmp/oracle.json
phase2/core-rs/target/debug/gkh-core-rs run-scenario \
  --input phase2/parity/scenarios/<id>.json --output /tmp/rust.json

# Bridge host smoke (manual; should wait for shutdown or EOF)
grounded-kernel/.venv/bin/python -u phase2/bridge/plugin_host.py
```

`run_parity.py` must run under system `python3`; it must not import
`grounded_kernel`. `oracle_runner.py` must be invoked with the oracle venv
Python and prepend `grounded-kernel/src` to `sys.path`.

No network calls, no model/LLM calls, no writes outside temp/report paths.
`phase2/core-rs/target/` and report files should follow repo `.gitignore`
policy; commit source + `Cargo.lock` only (do not commit large build outputs
unless lead asks).

---

## 4. CI gate expectations

All gates must be reproducible offline on the host (macOS/Linux POSIX):

1. **Format:** `cargo fmt --check` clean.
2. **Lint:** `cargo clippy --locked --offline --all-targets -- -D warnings`
   clean (no blanket `#![allow(...)]`; any necessary targeted allow carries a
   `reason = "..."`; note audit banned-pattern rule itself forbids bare
   `#[allow(` in Rust sources).
3. **Tests:** `cargo test --locked --offline` all pass + included integration
   tests (receipts/timeout/process-group, responses, context graph SQLite FFI,
   ledger, kernel verbs, audit, bridge policy/quarantine/lifecycle).
4. **Build:** debug + release `--locked --offline`; link against system
   `libsqlite3` verified (e.g. `otool -L` on macOS / `ldd` on Linux shows
   sqlite3; test calls `sqlite3_libversion`).
5. **Offline dependency/license audit:** `cargo metadata --locked --offline
   --format-version 1`; assert direct deps exactly pinned list in §2.1, all
   crates are from local cache/registry (no git deps/path escapes except
   workspace crate), licenses present for every crate and in allowlist
   (`MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`,
   `Zlib`, `MPL-2.0` as transitively needed by cached serde/indexmap etc.;
   deny missing/unknown/GPL/AGPL). No `rusqlite`/sqlite crate. Network blocked
   via `--offline`.
6. **Unsafe audit:** count/list `unsafe` occurrences; only `sqlite.rs` and the
   documented `libc::kill` process-group teardown blocks in `receipts.rs` and
   `bridge.rs`; every unsafe block has a `// SAFETY:` comment; no
   `unsafe_op_in_unsafe_fn` violations.
7. **Plugin-host boundary audit:** AST scan `phase2/bridge/plugin_host.py` and
   ensure it imports the real modules under `grounded-kernel/src` (no copied
   plugin sources under `phase2/bridge/`); assert no direct process-spawn API
   usage in `plugin_host.py` and in-scope real plugin modules; `plugin_host.py`
   never writes non-protocol stdout (test captures it).
8. **Parity:** `python3 phase2/parity/run_parity.py --all --json-out ...`
   exits 0: every case in `CASES.md` scenario dir passes with no seal
   validation failure; report records all cases, zero divergences. Selected
   Rust bridge policy/quarantine tests pass (not parity scenarios; D-04).
9. **Python non-regression:** `grounded-kernel` submodule tracked tree
   unchanged (`git -C grounded-kernel status --porcelain` empty; HEAD
   `d147e8f...`); Phase 0 conformance runner 19/19; run available Python test
   suite (at minimum `tests/` relevant modules; record any pre-existing
   failures honestly in report).
10. **Docs/schema validation:** scenario/result/bridge schemas parse as JSON;
    all `phase2/parity/scenarios/*.json` validate against
    `scenario.schema.json`; result from each runner validates against
    `result.schema.json` (harness check can use stdlib subset or optional
    `jsonschema` if available; do not add network deps to core).

---

## 5. Phase 2 gap register and owners (G2 exit requirement)

| Gap | What is excluded | Owner / next phase |
| :--- | :--- | :--- |
| G-01 | `MechanicalTaskLedger` + driver episode loop/DONE gates | Driver implementer (Phase 3+) |
| G-02 | LLM endpoints/router/llm prompts, ContextPager, compaction/CCR, provider config | LLM/runtime implementer |
| G-03 | Dynamic plugins: `register_plugin_code`, `build_tool`, persisted plugins, `evolve_plugin`/`compose_plugin`, sandboxing | Bridge implementer (requires separate sandbox design) |
| G-04 | Remaining ~57 verbs (`context`, `investigate`, `impact`, `navigate`, `rerun`, `audit_security`, `audit_wiring`, skills, recall/*, dream, etc.) | Core implementers module-by-module after G2 decision |
| G-05 | Daemon HTTP `/health`,`/ping`,`/v1/rpc`, `RemoteKernelProxy` | Boundary implementer |
| G-06 | CLI `parse_args`, help/status formatting, registry/pipeline/queue/qa commands | CLI implementer |
| G-07 | Live external CLIs/services: atheneum, magellan, mirage, memoria, web, envoy, llmgrep; ledger present-atheneum parity is call-shape only (C16 stretch) | Integrations implementer; ledger implementer for C16 |
| G-08 | Guards/signals (`SIGALRM` deadlines), HookBus/EventBus, worktrees, hardware lock, spawn workers | Runtime implementer |
| G-09 | Python float exponent formatting edge cases in JSON outputs | JSON implementer (fixture restriction; add formatter when needed) |
| G-10 | Windows/non-POSIX platforms | Platform phase |
| G-11 | Parity scenarios for bridge policy denial/quarantine and sidecar crash (asserted in Rust tests instead; D-04) | Bridge implementer tests; harness implementer if later needed |
| G-12 | Dynamic plugin lifecycle parity (Phase 0 case `plugin_dynamic_lifecycle` semantics) | Bridge/plugins implementer (part of G-03) |

No other gaps should be discovered silently: any divergence found while
implementing is either fixed to oracle parity or raised to the lead, added to
this register with rationale/owner, and documented as an accepted deviation in
`PARITY_CONTRACT.md`.

---

## 6. G2 exit gate mapping

Plan.md G2 gate:

1. **Golden fixtures pass with agreed equivalence on the slice** →
   `phase2/parity/run_parity.py --all` exits 0 over C01–C35 scenarios;
   every receipt seal independently valid; zero normalized divergences;
   report committed/attached (`phase2/parity/reports/last_run.{json,md}`).
2. **Existing Python plugin compatibility demonstrated through the bridge** →
   C29–C34 pass with real unmodified `gitops`, `repomap`, `ci` modules loaded
   by `phase2/bridge/plugin_host.py`; plugin outputs flow through core
   `make_response`/budget/receipts (C31 budget, C30/C32/C33 receipts);
   bridge policy/quarantine/lifecycle tests pass.
3. **No regression in full Python suite** → oracle submodule untouched at
   `d147e8f`; Phase 0 conformance 19/19; Python suite result recorded with any
   pre-existing failures catalogued.
4. **CI enforces Rust quality gates** → §4 gates all green in a single
   reproducible script/run; offline build/test + dependency/license audit.
5. **Parity gaps enumerated with owners** → §5 register; decision memo /
   updated parity scorecard in report states go/no-go for module-by-module
   migration.
6. **Measurements** → §7 artifacts recorded (startup, memory, test parity,
   migration complexity).

Deliverables checklist: Rust vertical slice crate, parity oracle runner +
differential harness + scenarios/report, documented deviations/contract,
working plugin bridge, CI audit/gates, measurements/parity scorecard.

---

## 7. Measurement expectations (plan step 7)

Produce `phase2/measurements/phase2-metrics.json` and
`phase2/measurements/COMPLEXITY.md` (implementers/harness; do not hand-wave):

### 7.1 Runtime / parity metrics

- Environment: OS + kernel, rustc/cargo version, Python version, SQLite
  version, git version, host arch, CPU model string.
- Startup:
  - `gkh-core-rs --version` wall time (5 runs, median/min/max).
  - Empty scenario (`{"operations":[{"op":"verb_status"}]}`) wall time via
    `gkh-core-rs run-scenario` vs `oracle_runner.py` (5 runs each; subtract
    process spawn baseline; note Python import cost).
  - Sidecar cold start (lazy spawn + first `plugin_manifest("gitops")`) and
    warm `plugin_invoke` overhead (compare 50 sequential git_log invokes in
    same session; report per-call ms and bridge JSON payload bytes).
- Memory: peak RSS (macOS `/usr/bin/time -l`, Linux `/usr/bin/time -v`) for
  one representative mixed scenario on both sides, and sidecar RSS separately
  (plus Rust core RSS).
- Token economy: `verb_list_plugins` full payload `token_estimate` (13
  plugins), per-plugin manifest/verbs token estimates (`len(default_json)//
  4`), and selected-three discovery subset estimate; state listing is at-rest
  and does not spawn sidecar. No premature optimization: just report exact
  quantities and overhead.
- Parity: number of scenarios/cases, operations executed, assertions/diff
  points, sealed receipts verified, divergences found+fixed, accepted
  deviations triggered (e.g. `<EPOCH_MS>`), test counts per side.
- Failure modes exercised: missing executable, timeout/process-group,
  corrupt/tampered ledger, audit FAIL/INCONCLUSIVE, plugin unknown
  plugin/verb, bridge policy denials/quarantine (Rust tests).

### 7.2 Migration complexity per module

For each module (`json`, `receipts`, `responses`, `sqlite`/`context_graph`,
`ledger`, `kernel verbs`, `audit`, `scenario/snapshot`, `plugins`, `bridge`,
`plugin_host.py`):

- Oracle source location(s) + LOC (Python), Rust files + LOC, ratio.
- Public API surface count (methods/functions), unsafe blocks/lines, FFI
  functions.
- Test count and coverage notes (unit/integration/parity cases touching).
- Elapsed implementation effort (hours, best-effort) and number of
  oracle-reading iterations.
- Divergences/bugs found during port (category: key order, float formatting,
  whitespace/strip, path resolution, subprocess semantics, buffer/tail,
  error text, budget shrink, SQLite text, plugin context, etc.).
- Remaining work/risk estimate for the rest of the package, extrapolated per
  module and per verb; confidence and top 3 risks.

Expected decision output: keep Python oracle, proceed module-by-module where
parity is demonstrated (plan G2), sidecar vs embedded CPython decision per
`phase2/bridge/EVAL.md`. Measurements are descriptive inputs, not thresholds
invented by this contract; report exact numbers and methodology so a later
lead can set gates.
