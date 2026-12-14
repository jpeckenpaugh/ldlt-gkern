# Phase 1 Overhead Measurements

Generated: `2026-12-14T23:21:35.808367+00:00`

All numbers below were produced by `phase1/measurements/run_measurements.py` using the real `gkh-adapter-host` binary and the three real production adapters against a temporary git repository. No numbers are estimated or fabricated.

## Method

- Host: `phase1/host-rs/target/debug/gkh-adapter-host`
- Bench iterations per adapter: `30` (one adapter process/WASM instance reused per bench run)
- CLI single-invocation repetitions per adapter: `8`
- Latency source: host `bench` JSON (`manifest_ms`, `init_ms`, `invoke_ms[]`, `shutdown_ms`); external wall time measured in Python around the CLI process.
- Peak RSS: macOS /usr/bin/time -l 'maximum resident set size' (bytes) for the host process; the sidecar/WASM guest runs inside or alongside the host invocation as described in caveats
- Manifest sizes: canonical compact JSON UTF-8 bytes and `bytes // 4` token estimate, collected by querying each real adapter's manifest (JSON-RPC `manifest` for sidecars; `gkh_manifest` via Node WebAssembly instantiation for the WASM guest).
- Conformance reference: `phase1/conformance/last_run.json`

## Environment

- cargo: `cargo 1.99.1 (5f94df478 2026-08-27)`
- git: `git version 2.54.0 (Apple Git-157)`
- node: `v26.12.0`
- platform: `macOS-27.0.1-arm64-arm-64bit`
- python: `3.9.6`
- rustc: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`

## Host and operation baselines

| baseline | count | min ms | median ms | mean ms | p95 ms | max ms |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `gkh-adapter-host --version` process wall | 10 | 2.290 | 2.442 | 2.473 | 2.867 | 2.867 |
| direct `git status --porcelain -b` (temp repo) | 30 | 6.763 | 7.320 | 7.377 | 8.078 | 8.218 |
| direct Python `gitops.git_status` (warm, venv) | 30 | 7.238 | 7.707 | 7.760 | 8.812 | 8.923 |

## Manifest and discovery catalog size

| adapter | transport | manifest bytes | manifest token estimate | discovery bytes | discovery token estimate |
| :--- | :--- | ---: | ---: | ---: | ---: |
| python-gitops | sidecar | 980 | 245 | 815 | 198 |
| node-gitops | sidecar | 982 | 245 | 817 | 199 |
| rust-gitops | wasm | 972 | 243 | 807 | 196 |

## Bench latency and memory (iterations = 30)

| adapter | manifest_ms | init_ms | invoke min | invoke median | invoke mean | invoke p95 | invoke max | total invoke ms | bench wall ms | host peak RSS bytes | shutdown_ms |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| python-gitops | 42.880 | 0.070 | 6.758 | 6.864 | 7.860 | 11.096 | 14.442 | 235.796 | 291.792 | 33570816 | 7.583 |
| node-gitops | 22.959 | 0.097 | 6.820 | 8.276 | 8.144 | 8.384 | 9.894 | 244.330 | 274.223 | 57344000 | 1.322 |
| rust-gitops | 377.744 | 0.056 | 6.693 | 6.732 | 6.878 | 8.098 | 9.623 | 206.344 | 594.284 | 20627456 | 4.711 |

Host `bench` summary values matched the runner's recomputation from `invoke_ms` for every adapter; `ok_count == iterations` and `error_count == 0` for all three.

## Single CLI invocation wall time

Full process wall time for `gkh-adapter-host invoke` (includes host process startup, adapter manifest/initialize/invoke/shutdown for that process), repetitions = 8:

| adapter | min ms | median ms | mean ms | p95 ms | max ms | one-shot peak RSS bytes |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| python-gitops | 59.988 | 61.031 | 60.960 | 62.544 | 62.544 | 33767424 |
| node-gitops | 35.063 | 35.527 | 35.851 | 37.057 | 37.057 | 55476224 |
| rust-gitops | 392.505 | 392.830 | 393.231 | 394.398 | 394.398 | 20791296 |

## Adapter source size and implementation effort notes

| adapter | source files | total lines | nonblank lines | bytes |
| :--- | :--- | ---: | ---: | ---: |
| python-gitops | adapter.py | 402 | 369 | 14620 |
| node-gitops | adapter.mjs | 434 | 413 | 12905 |
| rust-gitops | src/lib.rs, Cargo.toml | 897 | 840 | 28821 |

- Adapter source counts are the descriptor `source_paths` only (no target/, caches, fixtures, or reused grounded-kernel code).
- Python control adapter is a thin JSON-RPC shim that reuses grounded-kernel `plugins/gitops.py:git_status` unchanged; it carries no subprocess/network implementation itself (audited cooperative sidecar).
- Node adapter is a dependency-free ESM sidecar using only `node:readline` and host-brokered `host/exec`; its manifest/error handling is hand-written.
- Rust guest is `#![no_std]` + `alloc` with a hand-written JSON parser/writer, static arena allocator and only the four `gkh.*` host imports; imports are statically audited and enforced by the host (hard WASM sandbox).
- Host implementation (`phase1/host-rs/src/*.rs`) is 4510 lines across 10 files excluding tests/target, covering policy/manifest validation, sidecar JSON-RPC, wasmtime engine/limits, receipts/seals, budget/truncation and CLI.
- Conformance fixtures under `phase1/conformance/fixtures/` are test-only adapters (including four small Rust/WASM fixtures built offline); they are not production code and are excluded from sidecar source audits.

## Conformance result reference

Reference: `phase1/conformance/last_run.json` (generated `2026-12-14T23:21:03.681437+00:00`), exit_code=0, total=70 passed=69 failed=0 skipped=1, host cargo test rc=0.

## Honest caveats

- Sidecars (Python/Node) are audited cooperative processes, not OS-sandboxed: the host brokers commands and audits sources statically, but a malicious sidecar could read files or spawn processes directly with user privileges. WASM is a hard sandbox with no WASI/fs/net/process imports plus fuel, memory and epoch limits.
- Python/Node sidecar numbers include per-process interpreter startup (spawn + manifest + initialize); Node warm JIT and Python import time contribute to manifest_ms/init_ms. The WASM column includes wasmtime compilation/instantiation overhead and host fuel/epoch instrumentation.
- `manifest_ms` from host `bench` includes adapter startup plus the single manifest call/compile+instantiate; `init_ms` is initialize/gkh_init; `invoke_ms` is a full host invocation including callback execution (real `git status`), budget enforcement and envelope assembly. `shutdown_ms` includes sidecar shutdown/drop.
- Peak RSS comes from macOS `/usr/bin/time -l` `maximum resident set size` for the host CLI process and is reported in bytes. It may include child-process rusage reported to the parent by wait4 (especially sidecar memory) and is not a per-component breakdown; WASM guest memory is bounded by policy and lives inside the host process.
- Wall time for the benchmark CLI includes Python subprocess + `/usr/bin/time` wrapper overhead (~small relative to the 30-iteration loop); per-invocation CLI wall time includes full OS process startup and teardown, so it is much larger than the in-process bench `invoke_ms`.
- Timing was measured on a single local macOS machine under light load; run-to-run variance exists and these numbers are informational, not conformance pass/fail criteria.
- The host binary is the debug build (`target/debug/gkh-adapter-host`) because Phase 1 builds with `cargo build --offline`; a release build would change host CPU/latency numbers.
- Manifest token estimates use the protocol heuristic `len(canonical_json(value)) // 4` (compact ASCII JSON UTF-8 bytes // 4); discovery catalog token estimate comes from the host's `discover` output.
- The direct Python plugin baseline, when present, is warm in-process and excludes Python process startup; it uses the same real `gitops.git_status` plugin with a subprocess-backed context and is a rough reference, not an apples-to-apples host-protocol comparison.
