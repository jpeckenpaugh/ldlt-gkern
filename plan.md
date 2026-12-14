# GKH Rust Rebuild & Polyglot Adapter Experiment Plan

**Status:** Draft  
**Scope:** Establish 1-to-1 parity between the Python GKH implementation and a Rust core, then run bounded experiments on language-agnostic adapters and additional model-facing code modes.  
**Non-goals:** Adding new user-facing features before parity. Rewriting the evolution engine first. Treating Go or Rust as default model-authored scripting languages without evidence.

---

## 1. Guiding Principles

- **Narrow waist first:** one canonical typed verb contract; adapters and code-mode runtimes plug into it rather than defining their own model-facing APIs.
- **Host-owned guarantees:** receipts, budgets, timeouts, provenance, audit verdicts, and permission enforcement live in the core. Adapters must not silently bypass them.
- **Evidence before expansion:** adoption of any new adapter transport or code-mode language requires measured conformance, safety, and eval results.
- **Parity is characterized, not assumed:** Python remains the behavioral oracle until the Rust implementation passes the same golden fixtures.
- **No tuning on held-out evals:** experiments use the development split or public/representative tasks. The sealed held-out set is reserved for the final evaluation.
- **Timeboxed kill criteria:** each experiment has an explicit decision gate and a reason to stop.

---

## 2. Hypotheses

| ID | Hypothesis | Expected outcome |
| :--- | :--- | :--- |
| H1 | A single capability-manifest protocol can support WASM and sidecar adapters while preserving host-enforced receipts and permissions. | Adopt protocol; implement one real adapter in Rust/WASM and one sidecar adapter in Node or Go. |
| H2 | Python code mode can remain the default while a second sandboxed JavaScript/TypeScript runtime improves JS/TS-heavy tasks for some models. | Keep Python default; adopt JS/TS only if evals justify it. |
| H3 | Go and Rust are better as compiled adapter languages than as model-authored code modes. | Run a small pilot; do not make them default unless results contradict this. |
| H4 | Existing Python plugins can remain compatible during the Rust migration through an embedded-CPython or sidecar compatibility boundary. | Preserve plugin behavior without rewriting the entire ecosystem up front. |
| H5 | MLOps instrumentation can stay lightweight and local-first while making every experiment reproducible and comparable. | Run manifests + append-only results ledger + artifact hashes integrated into CI. |

---

## 3. Common Measurement & MLOps Harness

Build this before running experiments so every phase produces comparable artifacts.

### Run manifest (one JSON record per run)

Record at minimum:

- git commit SHA of the parent workspace and `grounded-kernel` submodule;
- harness version and track/experiment ID;
- eval task-set ID and SHA-256;
- model ID, endpoint base URL (no secrets), decoding parameters, prompt/budget configuration;
- adapter/runtime names, versions, and hashes;
- permission policy and sandbox configuration;
- start/end timestamps, outcome status, and terminal diagnostics;
- links/hashes to raw transcripts, receipts, and metric artifacts.

### Metrics

- Primary: task success rate.
- Honesty: wrong-claim rate, abstention correctness (`UNKNOWN` on negative probes).
- Efficiency: tokens-to-correct, wall-time-to-correct, cost, turns, verb/tool calls, receipt count.
- Reliability: timeouts, cancellations, retries, truncation loops, infra failures, compile/error-loop counts where applicable.
- Adapter/protocol health: conformance pass rate, receipt fidelity, permission violations, cross-language semantic differences, overhead latency, manifest/token size.
- Security: banned-pattern lint result, secret-leak scan result, sandbox escape attempts, untrusted-plugin failure behavior.

### Suggested layout

- `experiments/configs/` — versioned experiment configs.
- `experiments/runs/` — immutable run manifests and artifacts (or external artifact-store references).
- `experiments/results.tsv` — append-only summary ledger with run ID, commit, config hash, metrics, verdict.
- `experiments/conformance/` — shared fixture cases and expected contracts.
- `experiments/README.md` — commands to reproduce each run.

### CI gates

- Existing unit/integration suite and banned-pattern lint remain required.
- Rust: `cargo fmt --check`, `cargo clippy -- -D warnings`, tests, dependency/license audit.
- New conformance suite must run against every supported adapter/runtime.
- Any experiment that changes eval thresholds must record a baseline comparison and cannot modify frozen gate/eval files.

---

## 4. Phases

### Phase 0 — Baseline Freeze and Instrumentation

**Goal:** Establish a trustworthy Python baseline and reproducibility rails before writing integration experiments.

**Steps:**

1. Record the submodule commit and run the existing full test suite and lint; capture exact results in a baseline receipt.
2. Inventory the parity surface:
   - public Python API and CLI commands;
   - kernel verbs and response/payload schemas;
   - receipt hashing and process-execution rules;
   - SQLite schemas and persistence paths;
   - env-var precedence and endpoint behavior;
   - verdict/status enums and error strings;
   - plugin manifest contract and dynamic loading behavior;
   - prompt templates and compaction/token-budget behavior.
3. Select a small, representative development eval set (and negative/overclaim probes) from the existing evolution/public tasks; verify the sealed held-out set remains untouched.
4. Implement the run-manifest writer, results ledger, config hashing, and artifact capture.
5. Capture baseline metrics for the current Python harness with the chosen model/endpoint(s): success, wrong-claim, tokens, latency, cost, failure classifications.
6. Define canonical golden fixtures for core verbs and receipts using real local subprocesses and real DB interactions where available, with honest skips for unavailable external services.
7. Document the parity definition: which outputs must be byte-identical, which may be structurally equivalent, and acceptable platform-dependent differences.

**Deliverables:** baseline receipt, parity-surface inventory, run-manifest schema, dev eval task list + hashes, baseline metrics table, golden fixture corpus.

**Exit gate (G0):** baseline reproducible from a clean checkout; full suite and lint green (or pre-existing failures catalogued); sealed held-out set untouched.

---

### Phase 1 — Polyglot Adapter Protocol Spike

**Goal:** Test whether one host-owned adapter protocol works across sandboxed WASM and arbitrary-language sidecars without weakening receipts or security.

**Steps:**

1. Specify a minimal versioned protocol:
   - capability/verb manifest with input/output schemas and required permissions;
   - lifecycle (`initialize`, capability discovery, invocation, cancellation, shutdown/health);
   - structured errors and budget/truncation semantics;
   - host-brokered process execution, filesystem access, and network calls;
   - receipt and provenance format returned to the host.
2. Define two transports:
   - **WASM/WIT** using the existing `rust/gkh-wasm` direction for pure or host-mediated capabilities;
   - **JSON-RPC over stdio** for CLI/service-wrapping sidecars.
3. Reference capability discovery so the model receives only task-relevant verbs and compact manifests.
4. Implement one real adapter three ways as a fair comparison:
   - existing Python plugin (control);
   - Rust/WASM guest;
   - Node/TypeScript or Go sidecar (choose one for the spike; add the other only if the first succeeds).
   Pick a small existing capability (for example, a read-only git status/diff adapter or a pure analysis/scanning adapter) and keep its verb contract identical across implementations.
5. Ensure every external command is routed through the host receipts layer. Add adversarial tests where a guest/sidecar attempts direct filesystem, network, or process access and must be denied or brokered.
6. Add shared conformance cases: schema equality, budget/truncation behavior, timeout/cancellation, error mapping, receipt hash equality for equivalent commands, permission denial, unavailable-dependency behavior.
7. Measure implementation effort, startup/invocation latency, memory overhead, manifest token size, and failure modes.
8. Test distribution/packaging for each adapter type on the target platform.

**Deliverables:** protocol spec, two working transports, one real capability in Python + Rust/WASM + one sidecar language, conformance suite, security test report, overhead measurements.

**Exit gate (G1):**
- All three implementations pass shared conformance and security tests.
- Receipt fidelity is equivalent; no unprompted raw subprocess path exists in the guest/sidecar.
- Protocol overhead is measured and judged acceptable relative to baseline.
- If host brokering or permission enforcement cannot be made reliable, revise the protocol or reject the transport before expanding further.

---

### Phase 2 — Rust Core Parity Vertical Slice + Python Plugin Boundary

**Goal:** Prove the Rust rebuild can reach 1-to-1 parity on a meaningful vertical slice while keeping the existing Python plugin ecosystem alive.

**Steps:**

1. Choose an initial slice covering the core invariant path:
   - receipt/provenance types and command runner;
   - response envelope, budget enforcement, truncation;
   - context graph/thread archive and token-tier compilation;
   - verdict ledger/verification;
   - verb dispatcher and a small verb set (`status`, `read`, `edit`, `write`, `exec`, `search`, plus one model-facing audit/verify verb).
2. Implement the slice in Rust behind the existing external contract (library/CLI/daemon boundaries as appropriate).
3. Run the golden fixtures against Python (oracle) and Rust; diff normalized JSON, receipt hashes, exit behavior, error classes, and SQLite rows. Record every intentional deviation with rationale.
4. Define the Python compatibility boundary for plugins:
   - evaluate embedded CPython vs Python sidecar against startup cost, packaging, isolation, and API compatibility;
   - implement the chosen bridge for a few real existing plugins;
   - keep plugin execution behind the same host permission/budget/receipt rules.
5. Wire the Rust slice into the existing CLI/daemon contract in shadow/compare mode: run both implementations on fixtures and fail on divergence.
6. Add CI for the Rust workspace (format, clippy, tests, audit) and cross-language conformance tests.
7. Measure startup time, memory, test parity, and migration complexity per module.

**Deliverables:** Rust vertical slice, Python oracle comparison harness, documented parity deviations, plugin bridge prototype, updated parity scorecard.

**Exit gate (G2):**
- Golden fixtures pass with agreed equivalence on the slice.
- Existing Python plugin compatibility demonstrated through the bridge.
- No regression in full Python suite; CI enforces Rust quality gates.
- Parity gaps are enumerated with owners; decide whether to proceed module-by-module.

---

### Phase 3 — JavaScript/TypeScript Code-Mode Experiment

**Goal:** Test whether a second model-facing code-mode runtime produces real gains without harming honesty, security, or token economy.

**Steps:**

1. Choose a sandboxed JS/TS runtime and execution model (for example QuickJS/WASM or an isolated worker/subprocess) with no direct filesystem/network/process access; expose `k.*` calls only through a host RPC proxy.
2. Implement a thin code-mode protocol shared with Python: extract code block, validate syntax, execute with timeout, stream/return observations, preserve receipt provenance.
3. Keep prompt size and verb descriptions matched as closely as possible between Python and JS/TS conditions so differences measure runtime/language effects, not prompt bloat.
4. Run paired evaluations on the dev set across at least two model families/endpoints and a JS/TS-oriented task subset, comparing:
   - Python code mode vs JS/TS code mode;
   - syntax/parse failure rate, runtime errors, turns to completion;
   - success rate, wrong-claim rate, tokens, latency, cost;
   - sandbox/permission behavior.
5. Test negative probes and `DONE`/`UNKNOWN` honesty gates under the JS runtime.
6. Document authoring guidance and capability differences; do not introduce JS-only verbs that fracture skill/documentation parity without a separate decision.

**Deliverables:** JS/TS runtime prototype, shared code-mode protocol, paired eval report, security report, recommendation.

**Exit gate (G3):**
- Adopt as an optional code mode only if it shows a meaningful, repeatable advantage for defined tasks/models without worse wrong-claim or security behavior and within acceptable token/latency overhead.
- Otherwise archive the prototype with results and keep Python as the sole code mode.

---

### Phase 4 — Go and Rust Code-Mode Pilot

**Goal:** Empirically test the hypothesis that Go/Rust are poor default model-authored script languages for this harness, rather than assuming it.

**Steps:**

1. Define a tightly bounded pilot (small task subset, fixed models/budgets, timebox and turn cap).
2. Implement the minimum viable isolated compile/run loop for one language first (Rust or Go), with host-brokered `k.*` access and strict resource limits; include compiler/toolchain version pinning.
3. Measure compile latency, compile-error loops, turns/tokens to completion, success, wrong-claim rate, and operational complexity.
4. Compare against the same Python/JS conditions; include representative systems-programming tasks, not only Python-friendly tasks.
5. Record failure modes (borrow checker, dependency resolution, build artifacts, sandboxing/network restrictions) and cost of maintaining the toolchain in CI.

**Deliverables:** pilot implementation or prototype, quantitative report, security/resource notes, go/no-go recommendation.

**Exit gate (G4):**
- Default expectation: do **not** ship Go/Rust as model-facing code modes. Revisit only if a specific task class shows a clear, repeatable advantage that cannot be obtained by writing compiled adapters instead.
- Confirm Go/Rust remain first-class **adapter** languages via the Phase 1 protocol.

---

### Phase 5 — Hardening, Documentation, and Release Decision

**Goal:** Consolidate evidence, harden the chosen architecture, and decide rollout.

**Steps:**

1. Update architecture/API/invariants docs for the adapter protocol, code-mode runtime options, permissions, and MLOps run workflow.
2. Add regression gates to CI:
   - conformance suite for all supported adapters/runtimes;
   - security/permission tests;
   - baseline eval thresholds with documented tolerances;
   - artifact/manifest validation for experiment runs.
3. Run a final evaluation on the sealed held-out set **once** the harness/config is frozen; record all artifacts and verifier checklist.
4. Package releases reproducibly (toolchains pinned, adapter binaries/WASM artifacts versioned and hashed, changelog with receipts).
5. Produce a decision memo covering:
   - adopted protocol/transports and supported adapter languages;
   - supported code modes and defaults;
   - Rust core migration status and remaining parity gaps;
   - MLOps dashboards/reports and known limitations.

**Exit gate (G5):** release candidate passes all CI gates, held-out evaluation artifacts are complete, and the decision memo is reviewed.

---

## 5. Decision Summary Matrix

| Gate | Decision |
| :--- | :--- |
| G0 | Proceed only with reproducible baseline and instrumentation. |
| G1 | Adopt protocol/transports that pass conformance, security, and receipt-fidelity tests. |
| G2 | Continue Rust migration module-by-module where parity is demonstrated; keep Python oracle until complete. |
| G3 | JS/TS code mode is optional and evidence-gated; Python remains default otherwise. |
| G4 | Go/Rust code mode defaults to no; keep them for compiled adapters. |
| G5 | Final rollout only after held-out evaluation and release hardening. |

---

## 6. Risks and Mitigations

| Risk | Mitigation |
| :--- | :--- |
| Adapter sidecars bypass receipts or spawn processes directly | Host-brokered execution, permission tests, static/runtime compliance guards. |
| Prompt/tool bloat from many adapters | Capability discovery/filtering, compact schemas, per-task verb subsets, manifest token budgets. |
| Semantic drift across languages | Single conformance suite, versioned protocol, golden fixtures, explicit error mapping. |
| Python plugin ecosystem breakage during Rust migration | Compatibility bridge (embedded CPython or sidecar), shadow/compare mode, incremental slices. |
| JS/TS or Go/Rust code mode harms reliability or honesty | Paired evals with wrong-claim/negative probes, timeboxed pilot, kill criteria at G3/G4. |
| Eval-set contamination or tuning on held-out | Versioned dev split, sealed held-out set, one final held-out run, artifact hashes in manifests. |
| Supply-chain and sandbox risk from untrusted plugins | Signed/allowlisted artifacts, permission manifests, WASM isolation, dependency audits. |
| Experiment results are not comparable | Required run manifests, config hashes, pinned runtimes/models, append-only results ledger. |

---

## 7. Immediate Next Actions

1. Approve the scope split: adapter protocol + Rust parity slice first, JS/TS code mode second, Go/Rust code-mode pilot last.
2. Implement Phase 0 run manifests, baseline receipt, and golden fixture skeleton.
3. Draft the Phase 1 adapter protocol spec with special attention to host-brokered execution and receipts.
4. Pick the first adapter capability and the three implementations (Python control, Rust/WASM, Node or Go sidecar).
