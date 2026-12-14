# Phase 1 Report — Polyglot Adapter Protocol Spike

**Status:** Complete — G1 gate passed with documented limits
**Date:** 2026-12-14 UTC
**Scope:** One real capability (`git_status`) implemented behind `gkh-adapter/1.0` three ways: existing Python plugin control, Node sidecar, Rust/WASM guest.
**LLM work:** Deferred by decision; no model-dependent eval or baseline was run in this phase.

---

## 1. Deliverables

| Deliverable | Location |
| :--- | :--- |
| Protocol v1 specification | `phase1/PROTOCOL.md` |
| Capability WIT interface | `phase1/wit/adapter.wit` |
| JSON Schemas | `phase1/schemas/*.schema.json` |
| Protocol/host README + security limits | `phase1/README.md`, `phase1/PROTOCOL.md §9` |
| Rust host (`gkh-adapter-host`) | `phase1/host-rs/` |
| Python control adapter (reuses real `gitops.py`) | `phase1/adapters/python_gitops/` |
| Node sidecar adapter | `phase1/adapters/node_gitops/` |
| Rust/WASM guest adapter | `phase1/adapters/rust_gitops/` |
| Conformance cases + runner + fixtures | `phase1/conformance/` |
| Measurements + method/caveats | `phase1/measurements/` |

The host enforces policy, permissions, path containment, brokered execution, receipt sealing/chaining, budget/truncation, timeouts, provenance and structured errors. Adapters cannot mint receipts.

---

## 2. Verification results

### Conformance and security

Command:
```bash
/usr/bin/python3 phase1/conformance/run_conformance.py --report phase1/conformance/last_run.json
```

Result: **exit 0 — total=70, passed=69, failed=0, skipped=1**
The single skip is the explicitly optional `cancel-notification` case (not required for G1).

Covered:
- Manifest/discovery parity across Python, Node and Rust/WASM adapters.
- `git_status` clean, dirty, non-git, unknown verb, invalid args, missing/relative/outside/symlink-escape paths.
- Budget truncation and exact-boundary behavior with full receipt preservation.
- Host-enforced exec allowlist denial (manifest overreach and callback-time denial), verb denial, workspace escape, symlink escape.
- GKH-compatible receipt fields + canonical SHA-256 seal recomputation + chained receipts + per-response reset.
- Host unit tests: **54 passed, 0 failed** (`cargo test --offline` in `phase1/host-rs`): canonical JSON/ASCII, oracle seal vectors, receipt chain, budget shrink, policy/manifest validation, path escapes, timeout/process-group kill, sidecar lifecycle/callback/collision/stdout purity, Wasmtime forbidden imports/fuel/memory/epoch timeout, persistent bench reuse.
- Wasmtime sandbox: production WASM guest imports exactly the four allowed `gkh.*` functions, no WASI/fs/net/process imports; forbidden-import fixture rejected, fuel exhaustion, memory limit, and wall-clock timeout all produce structured errors.
- Sidecar static source audits: Python and Node production adapters contain no direct process/filesystem/network APIs; Node imports only `node:readline`.
- Offline builds: host pins `wasmtime = "=27.0.0"` and builds with `cargo build --offline`; guest builds with `cargo build --release --target wasm32-unknown-unknown --offline`.

### Measurements (actual run)

Source: `phase1/measurements/MEASUREMENTS.md` / `measurements.json` (debug host, 30 bench iterations, single local macOS arm64 machine).

| adapter | transport | manifest | invoke median | invoke p95 | one-shot CLI median | host peak RSS (bench) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| python-gitops | JSON-RPC sidecar | 980 B / 245 tok | 6.864 ms | 11.096 ms | 61.031 ms | 33.6 MB |
| node-gitops | JSON-RPC sidecar | 982 B / 245 tok | 8.276 ms | 8.384 ms | 35.527 ms | 57.3 MB |
| rust-gitops | WASM (wasmtime 27) | 972 B / 243 tok | 6.732 ms | 8.098 ms | 392.830 ms | 20.6 MB |

Adapter source sizes: Python 402 lines (thin shim reusing the real `gitops` plugin), Node 434 lines, Rust/WASM 881 lines + manifest. Host implementation ~4.5k lines Rust. Rust/WASM has much higher one-shot/manifest startup due to Wasmtime compilation, but competitive warm invoke latency and lowest RSS; Node has fastest one-shot CLI; Python reuses the oracle plugin with little new code.

---

## 3. Documented deviations and honest limits

1. **Budget estimate encoding:** protocol v1 uses compact canonical ASCII JSON bytes // 4 (documented in PROTOCOL §5.1) instead of the Python oracle's whitespace-spaced `json.dumps` estimate. Shrink algorithm and marker semantics otherwise mirror GKH.
2. **Envelope shape:** protocol envelopes are flat (`payload`, `ok`, `provenance`, `error`) and resets the receipt chain per response; receipt fields and seals match the oracle.
3. **Path errors:** missing/outside/symlink path errors are structured protocol errors rather than oracle `KernelError` text.
4. **Truncation marker mirror:** when truncation occurs, `truncation_note` is placed in `payload` and mirrored top-level, matching the response schema/conformance contract.
5. **Sidecars are cooperative, not OS-sandboxed.** Python/Node sidecars run with user privileges and are mitigated by host brokering plus static source audits; a malicious sidecar could bypass the protocol unless OS-sandboxed later. WASM is a hard sandbox.
6. **Optional cancellation:** `cancel-notification` is an honest skip; host deadlines and kill-on-timeout are tested, but explicit cancel RPC is not implemented in v1.

---

## 4. G1 gate assessment

**G1 criteria from `plan.md`:**
- All three implementations pass shared conformance and security tests — **met** (69 passed, 0 failed, 1 optional skip; 54 Rust host tests pass).
- Receipt fidelity is equivalent and no unprompted raw subprocess path exists in guest/sidecar — **met via protocol tests + static audits**, with sidecar cooperative-security caveat documented. WASM hard-enforced.
- Protocol overhead measured and acceptable — **met**: warm invoke medians ~6.7–8.3 ms, dominated by real `git` subprocess (~7.3 ms direct baseline); manifest/discovery ~800 B / ~200 tok; Rust/WASM cold start is ~393 ms one-shot, which is acceptable for optional use but a consideration for daemon/persistent designs.

**Decision:** **Pass G1.** Proceed to Phase 2 (Rust core parity vertical slice + Python plugin compatibility boundary), keeping the documented limits:
- Treat sidecar adapters as audited cooperative processes; OS sandboxing is a future hardening item.
- Keep adapter manifests compact and discovery-filtered to protect token economy.
- Do not expand verb surface per adapter without a separate decision.
- Keep LLM-dependent baseline/eval work deferred until the planned later eval pass.
