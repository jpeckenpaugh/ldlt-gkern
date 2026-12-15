# ldlt-gkern — Grounded Kernel Harness Rust Rebuild & Polyglot Code-Mode Research

[![CI](https://github.com/jpeckenpaugh/ldlt-gkern/actions/workflows/ci.yml/badge.svg)](https://github.com/jpeckenpaugh/ldlt-gkern/actions/workflows/ci.yml)

`ldlt-gkern` is a research and reimplementation workspace for the **Grounded
Kernel Harness (GKH)**. Its primary goal is a parity-first **Rust rebuild** of
the Python GKH oracle (`grounded-kernel`, pinned as a submodule at
`d147e8fc9b4e7b81fe915636bb87f88753635bd8`), paired with bounded experiments
that test:

1. whether one **polyglot adapter protocol** can host Python, Node and
   Rust/WASM capabilities behind a host-owned security/receipt boundary
   (Phase 1);
2. how much of the Python kernel can be rebuilt in Rust with **1-to-1
   differential parity** while keeping the existing Python plugin ecosystem
   alive through a sidecar bridge (Phase 2);
3. whether a **sandboxed JavaScript/TypeScript code-mode** runtime can
   complement the default Python code mode without weakening honesty,
   security or token economy (Phase 3 — prototype complete, model evals
   deferred).

The Python oracle is the behavioral authority until the Rust implementation
passes the same golden fixtures. No LLM/paired-model evaluation has been run:
the honest environment status is **`DEFERRED_NO_ENDPOINT`**, `model_calls:
false`, and **Python remains the default code mode**. No model baseline,
success, wrong-claim, token, latency or cost numbers exist or were
fabricated.

---

## Origin & Attribution

This repository is adapted from
[oldnordic/grounded-kernel](https://github.com/oldnordic/grounded-kernel),
pinned as the `grounded-kernel` git submodule at commit
[`d147e8fc9b4e7b81fe915636bb87f88753635bd8`](https://github.com/oldnordic/grounded-kernel/commit/d147e8fc9b4e7b81fe915636bb87f88753635bd8)
(GPL-3.0). The upstream project is the Python oracle; this repository adds
the Rust rebuild, differential parity experiments, polyglot adapter protocol,
and sandboxed JS code-mode research.

This repository is a fresh derivative workspace, not a GitHub fork; the
upstream lineage is tracked explicitly through this attribution and the
`grounded-kernel` submodule pointer. Upstream issues and changes belong in
its own tracker; this repository does not modify the pinned oracle source.

---

## Repository map

| Path | Purpose |
| :--- | :--- |
| `experiments/` | Phase 0 baseline receipt, run-manifest/MLOps ledger harness, parity-surface inventory, 19-case golden conformance corpus, development eval set. See [`experiments/README.md`](experiments/README.md) and [`experiments/PHASE0_REPORT.md`](experiments/PHASE0_REPORT.md). |
| `phase1/` | Polyglot adapter protocol `gkh-adapter/1.0`: protocol/WIT/schemas, Rust host (`gkh-adapter-host`), Python + Node sidecar adapters, Rust/WASM guest, conformance/security fixture suite, measurements. See [`phase1/README.md`](phase1/README.md), [`phase1/PROTOCOL.md`](phase1/PROTOCOL.md), [`phase1/REPORT.md`](phase1/REPORT.md). |
| `phase2/` | Rust core parity vertical slice (`gkh-core-rs`) + Python plugin sidecar bridge (`phase2/bridge/`), differential parity harness/scenarios, dependency/unsafe/boundary audits, measurements. See [`phase2/README.md`](phase2/README.md), [`phase2/PARITY_CONTRACT.md`](phase2/PARITY_CONTRACT.md), [`phase2/BRIDGE_PROTOCOL.md`](phase2/BRIDGE_PROTOCOL.md), [`phase2/REPORT.md`](phase2/REPORT.md). |
| `phase3/` | Sandboxed JS/TS code-mode prototype (Rust host `gkh-code-mode-host`, Node `--permission` + `vm` runner, Python control runner), 58-case conformance/security suite, deferred paired-eval scaffold. See [`phase3/README.md`](phase3/README.md), [`phase3/CODE_MODE_CONTRACT.md`](phase3/CODE_MODE_CONTRACT.md), [`phase3/eval/EVAL_PLAN.md`](phase3/eval/EVAL_PLAN.md), [`phase3/REPORT.md`](phase3/REPORT.md). |
| `config/` | Machine-readable repo config (`default.json`), JSON Schema (`default.schema.json`) and field docs. See [`config/README.md`](config/README.md). |
| `grounded-kernel/` | Python oracle git submodule at `d147e8f`. **Do not modify tracked files**; verification requires it clean before and after. |
| `plan.md` | Original research plan, gates (G0–G3) and phase roadmap. |

### Architecture and phase map

```
                    Python oracle (grounded-kernel, pinned d147e8f)
                                 │
        ┌────────────────────────┼──────────────────────────────┐
        │                        │                              │
  Phase 0: baseline      Phase 1: adapters            Phase 2: Rust core
  conformance 19/19      host-owned policy/receipts    parity slice 34/34
  MLOps manifest/ledger  Python/Node sidecars +        + Python plugin bridge
  dev eval (no endpoint) Rust/WASM guest               (host-brokered host.exec)
        │                        │                              │
        └────────────────────────┴──────────────────────────────┘
                                 │
                    Phase 3: code-mode prototype
                    one NDJSON JSON-RPC protocol
                    JS: Node --permission + vm (async k.*)
                    Python: -I -B restricted globals (sync k.*)
                    58/58 conformance/security; LLM evals deferred
                    → Python stays default; G3 decision deferred
```

- **Phase 0 — Baseline freeze & instrumentation:** golden oracle conformance
  19/19, 32-test stdlib manifest/ledger tooling, 14-task development eval set
  (validation 11/11), sealed held-out set verified untouched. The full
  upstream oracle unittest suite is honestly recorded as environment-blocked
  (missing `magellan`/`atheneum`, `python` shim, macOS bash 3.2 `mapfile`,
  `/var` path mismatch); see [`experiments/PHASE0_REPORT.md`](experiments/PHASE0_REPORT.md).
- **Phase 1 — Polyglot adapter protocol spike:** one `git_status` capability
  implemented as Python sidecar, Node sidecar and Rust/WASM guest behind a
  Rust host that owns policy, execution brokering, receipts/seals, budgets,
  timeouts and provenance. 69 passed / 0 failed / 1 optional skip
  (`cancel-notification`) out of 70 conformance cases; 54 Rust host tests.
  Sidecars are cooperative (not OS-sandboxed); WASM is a hard sandbox.
- **Phase 2 — Rust core parity vertical slice:** Python-compatible JSON,
  errors, receipts/seals, responses/budgets, context graph + SQLite archive,
  local-first hash-chained ledger, kernel session verbs, and a persistent
  Python plugin sidecar bridge (`gitops`, `repomap`, `ci`). 34/34 differential
  parity scenarios, 70 Rust tests, 15/15 offline CI gates (fmt, clippy,
  dependency/unsafe/boundary audits, oracle conformance, parity, bridge).
  Remaining out-of-slice gaps are enumerated with owners in
  `phase2/README.md §5` and `phase2/REPORT.md §3`.
- **Phase 3 — Sandboxed JS/TS code mode prototype:** shared code-mode
  protocol/host with verb whitelist, budgets, receipts, console capture,
  timeouts/process-group kill, extraction CLI and deferred eval scaffolding.
  58/58 conformance/security cases, 30/30 Rust host tests, CI green for the
  implemented scope. **LLM-dependent paired evals were not run.**

### Phase status

| Phase | Scope | Verification status | Model / LLM eval status | Gate decision |
| :--- | :--- | :--- | :--- | :--- |
| **Phase 0** | Baseline, MLOps manifest/ledger, parity surface, conformance, dev eval | Complete with documented environment limitations — golden conformance 19/19; MLOps tests 32/32; dev-eval validation 11/11; full oracle unittest suite environment-blocked (9 failures / 104 errors / skipped counts vary 119–120) | **`DEFERRED_NO_ENDPOINT`** — no model calls, no fabricated baseline; `model_id: unavailable-no-endpoint` | G0 met with documented exception |
| **Phase 1** | Polyglot adapter protocol (`gkh-adapter/1.0`) | Complete — conformance **69 passed, 0 failed, 1 optional skip** of 70; 54 host tests; offline Rust/WASM builds | **Deferred by decision** — no model-dependent eval or baseline | G1 passed with documented limits (sidecars cooperative; optional cancel skipped) |
| **Phase 2** | Rust core parity vertical slice + Python plugin bridge | Complete — differential parity **34/34**; 70 Rust tests; **15/15** CI gates; oracle submodule clean at `d147e8f` | **Deferred by decision** — no model calls or LLM-dependent evals | G2 passed with documented gaps (C16 stretch, out-of-slice gaps in README §5) |
| **Phase 3** | Sandboxed JS/TS code-mode prototype + Python control runtime | Prototype/host/runtime complete — conformance/security **58/58**; 30 host tests; CI green; Python oracle untouched | **`DEFERRED_NO_ENDPOINT`** — `model_calls_made: 0`; no baseline exists or is fabricated; real tokenizer `UNAVAILABLE` | G3 adoption **deferred**; **Python remains the default code mode**, JS is optional prototype |

---

## Quickstart (fresh clone)

Requirements: `git`, [`uv`](https://docs.astral.sh/uv/), Rust via
`rustup` (the repo pins `1.99.1`), and Node `26.12.0` (e.g. via `nvm use`).
The root Python project uses `pyproject.toml`/`uv.lock` and the pinned
`.python-version` (Python 3.13).

```bash
git clone --recurse-submodules https://github.com/jpeckenpaugh/ldlt-gkern.git
cd ldlt-gkern

# Root Python environment and test suite
uv sync
uv run pytest -v

# Validate repo configuration and toolchain pins
make config-check
```

If you cloned without submodules:

```bash
git submodule update --init --recursive
```

The Rust components build **offline** using committed `Cargo.lock` files and
local caches:

```bash
# Phase 1 host + Rust/WASM guest + conformance
(cd phase1/host-rs && cargo build --offline && cargo test --offline)
(cd phase1/adapters/rust_gitops && cargo build --release --target wasm32-unknown-unknown --offline)
python3 phase1/conformance/run_conformance.py

# Phase 2 core + bridge tests + full CI gates
(cd phase2/core-rs && cargo test --locked --offline)
bash phase2/ci/check_phase2.sh

# Phase 3 code-mode host + conformance + CI
(cd phase3/host-rs && cargo test --locked --offline)
bash phase3/ci/check_phase3.sh
```

The oracle commands expect the submodule's virtualenv at
`grounded-kernel/.venv/bin/python` (its baseline packages installed; see
`experiments/PHASE0_BASELINE.md`). Do not modify tracked files in
`grounded-kernel/`.

---

## Test & verification matrix

| Area | Command | Expected / notes |
| :--- | :--- | :--- |
| Root suite | `uv run pytest -v` (or `make test`) | Root tests covering config, pins, docs and workspace structure. Requires `uv sync` and `pyproject.toml`/`uv.lock`. |
| Config + pins | `make config-check` | Parses `config/default.json` + `config/default.schema.json`; checks required keys, relative paths, `DEFERRED_NO_ENDPOINT`, `model_calls: false`, and pin-file agreement (Python 3.13, Rust 1.99.1 + rustfmt/clippy, Node 26.12.0). |
| Experiments unit tests | `python3 -m unittest discover -s experiments/tests` | Stdlib-only MLOps harness tests (32 tests). |
| Phase 0 / oracle golden conformance | `grounded-kernel/.venv/bin/python experiments/conformance/runner.py` (or `make test-oracle`) | **19 passed, 0 failed, 0 skipped**; deterministic stdout hash across fresh runs. |
| Phase 0 dev-eval validation | `python3 experiments/dev_eval/validate_dev_eval.py` | 11 checks pass; no LLM calls. |
| Phase 1 adapter conformance | `python3 phase1/conformance/run_conformance.py` (or `make test-phase1`) | **69 passed, 0 failed, 1 optional skipped** (total 70); exit 0. Report: `phase1/conformance/last_run.json`. |
| Phase 2 CI gates | `bash phase2/ci/check_phase2.sh` (or `make test-phase2`) | **15/15 gates passed**, including fmt/clippy, 70 Rust tests, dependency/unsafe/boundary audits, oracle 19/19, bridge tests, parity **34/34**. Log: `phase2/ci/last_run.txt`. |
| Phase 3 CI gates | `bash phase3/ci/check_phase3.sh` (or `make test-phase3`) | **PASS** — host fmt/clippy/30 tests, runtime audits, oracle 19/19, conformance/security **58/58**, prompt parity, deferred-eval/no-model-call checks, measurements freshness. Log: `phase3/ci/last_run.txt`. |
| Phase 3 conformance directly | `python3 phase3/conformance/run_conformance.py --all --node "$(command -v node)" --python grounded-kernel/.venv/bin/python --runtimes-dir phase3/runtimes` | **58/58 passed, 0 failed, 0 pending, 0 skipped** (after host/runtimes built). |
| Phase 3 deferred eval status | `python3 phase3/eval/eval_driver.py --status` / `--dry-run` | Reports `eval_status: DEFERRED_NO_ENDPOINT`, `model_calls_made: 0`; no network calls; no ledger row. |
| CI workflow | `.github/workflows/ci.yml` | Runs the root suite, config check, and phase verification gates on push/PR (see workflow file for exact matrix). |
| Docker build | `docker build -t ldlt-gkern:local .` (or `make docker-build`) | Uses root `Dockerfile`; builds the reproducible check image without model calls or secrets. |
| Full upstream oracle suite | `(cd grounded-kernel && .venv/bin/python -m unittest discover -s tests)` | Known environment-blocked baseline (938 ran; 9 failures / 104 errors / 119–120 skipped from missing `magellan`/`atheneum`, `python` shim, macOS bash 3.2, `/var` symlink); not a new regression. |

---

## Toolchain pins

| Tool | Pinned version | Pin file | Notes |
| :--- | :--- | :--- | :--- |
| Python | **3.13** | [`.python-version`](.python-version) | Used by `uv`/root project. The oracle submodule has its own venv at `grounded-kernel/.venv/bin/python` for oracle runs (baseline docs record 3.15 there). |
| Rust | **1.99.1** | [`rust-toolchain.toml`](rust-toolchain.toml) | Channel `1.99.1` with `rustfmt` and `clippy`; also drives `phase1`/`phase2`/`phase3` crates. WASM target `wasm32-unknown-unknown` is needed for the Phase 1 guest. |
| Node | **26.12.0** | [`.nvmrc`](.nvmrc) | Needed for Phase 1 Node sidecar and Phase 3 `--permission` + `vm` JS runner. |

`config/default.json` mirrors these pins and is checked against the pin files
by `make config-check`. Rust crate dependencies are additionally locked by
committed `Cargo.lock` files (Phase 1 host pins `wasmtime = "=27.0.0"` for
offline builds; Phase 2/3 use `--locked --offline`).

---

## Configuration

[`config/default.json`](config/default.json) is the canonical machine-readable
config (schema: [`config/default.schema.json`](config/default.schema.json),
docs: [`config/README.md`](config/README.md)). It records project metadata,
the pinned oracle revision and relative workspace/submodule paths, runtime
pins, canonical/per-phase commands, expected conformance counts, artifact and
report paths, network/security policy, and the deferred LLM-eval status.

```json
{
  "llm_eval": {
    "status": "DEFERRED_NO_ENDPOINT",
    "model_calls": false,
    "default_code_mode": "python"
  }
}
```

No secrets belong in config, manifests, reports or artifacts. Any future
model endpoint configuration comes only from environment variables
(`GKH_LLM_BASE_URL`, `GKH_LLM_API_KEY`, `GKH_LLM_MODEL`) and is never
persisted or logged.

---

## Security & reproducibility caveats

- **No LLM/paired evals have passed or been run.** Status is
  `DEFERRED_NO_ENDPOINT`; `model_calls_made: 0`; no success, wrong-claim,
  token, latency or cost baseline exists, and none may be fabricated. The
  Phase 3 G3 decision is deferred; **Python code mode remains the default**.
- **Sandboxes are layered, not absolute.** Phase 3 JS uses Node's
  `--permission` model as process-level defense-in-depth plus a fresh `vm`
  context; `vm` is **not** a hard security boundary. The Python control
  runner (`-I -B`, restricted globals/AST checks) is **not** OS-sandboxed and
  runs with the runner user's OS privileges. Phase 1 Python/Node sidecars are
  cooperative, not OS-sandboxed; the Rust/WASM guest is sandboxed by
  Wasmtime (fuel, memory, epoch timeout, import allowlist). `k.exec` is a
  host-brokered, receipted capability, not a sandbox.
- **Host owns effects.** Policy, path containment, executable allowlists,
  budgets/truncation, timeouts/process-group kill, command receipts/seals and
  provenance are host-owned; adapters/runtimes cannot mint receipts.
- **Oracle submodule is read-only evidence.** `grounded-kernel` must remain
  clean at `d147e8fc9b4e7b81fe915636bb87f88753635bd8` before and after
  verification; scripts check this explicitly.
- **Offline and reproducible.** Rust builds use `--locked --offline` where
  applicable; verification/CI makes no network or model calls. Run manifests
  record hashes/mutable-state honesty (including dirty/unavailable submodule
  state) and the results ledger is append-only.
- **Environment-blocked full oracle suite.** The known macOS baseline
  failures/errors in the upstream Python oracle suite are documented in
  `experiments/PHASE0_REPORT.md` and are not masked; conformance stays 19/19.

### Evidence links

- Phase reports: [`experiments/PHASE0_REPORT.md`](experiments/PHASE0_REPORT.md),
  [`phase1/REPORT.md`](phase1/REPORT.md),
  [`phase2/REPORT.md`](phase2/REPORT.md),
  [`phase3/REPORT.md`](phase3/REPORT.md)
- Contracts: [`phase1/PROTOCOL.md`](phase1/PROTOCOL.md),
  [`phase2/PARITY_CONTRACT.md`](phase2/PARITY_CONTRACT.md),
  [`phase2/BRIDGE_PROTOCOL.md`](phase2/BRIDGE_PROTOCOL.md),
  [`phase3/CODE_MODE_CONTRACT.md`](phase3/CODE_MODE_CONTRACT.md),
  [`phase3/eval/EVAL_PLAN.md`](phase3/eval/EVAL_PLAN.md)
- Conformance reports: `experiments/conformance/last_run.json`,
  `phase1/conformance/last_run.json`,
  `phase2/parity/reports/last_run.json`,
  `phase3/conformance/reports/last_run.json`
- CI logs: `phase2/ci/last_run.txt`, `phase3/ci/last_run.txt`
- Measurements: [`phase1/measurements/MEASUREMENTS.md`](phase1/measurements/MEASUREMENTS.md),
  [`phase2/measurements/MEASUREMENTS.md`](phase2/measurements/MEASUREMENTS.md),
  [`phase2/measurements/COMPLEXITY.md`](phase2/measurements/COMPLEXITY.md),
  [`phase3/measurements/latest.md`](phase3/measurements/latest.md)
- Baseline receipt and ledger: `experiments/runs/phase0-baseline/baseline.json`,
  `experiments/results.tsv`
