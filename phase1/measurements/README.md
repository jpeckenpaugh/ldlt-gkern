# Phase 1 Measurements

`run_measurements.py` is a stdlib-only Python 3.9+ script that measures protocol
overhead for all three Phase 1 production adapters (`python-gitops`,
`node-gitops`, `rust-gitops`) using the real `gkh-adapter-host` binary:

```bash
/usr/bin/python3 phase1/measurements/run_measurements.py
# writes phase1/measurements/measurements.json and MEASUREMENTS.md
```

What it does, honestly and locally:

- Ensures the host binary (`cargo build --offline`) and Rust/WASM guest
  (`cargo build --release --target wasm32-unknown-unknown --offline`) exist.
- Creates a fresh temp git repository (`main`, committed `a.txt`) with an
  absolute-workspace default policy and `GIT_CEILING_DIRECTORIES` isolation.
- Probes each adapter's real manifest (sidecar JSON-RPC `manifest`; WASM
  `gkh_manifest` via a Node `WebAssembly` instantiation) and records canonical
  JSON byte size and `bytes // 4` token estimate.
- Runs `gkh-adapter-host discover` for each adapter and records catalog size and
  host-reported `token_estimate`.
- Runs `gkh-adapter-host bench` with 30 iterations per adapter (one adapter
  process/WASM instance reused) and records `manifest_ms`, `init_ms`,
  `invoke_ms` (min/max/mean/median/p95/total), `shutdown_ms`, external wall
  time, and host process peak RSS from `/usr/bin/time -l` (bytes).
- Runs 8 single CLI `invoke` processes per adapter for end-to-end process wall
  time, plus one-shot peak RSS.
- Measures host `--version` process startup and direct `git status --porcelain -b`
  baselines, and (when the grounded-kernel venv is available) a warm in-process
  direct `gitops.git_status` Python plugin baseline.
- Counts adapter source lines from each descriptor's `source_paths` (and notes
  reused Python plugin lines separately) and host source LOC for effort notes.
- Reads `phase1/conformance/last_run.json` by reference (does not rerun or
  fabricate conformance results).

`measurements.json` is the machine-readable record; `MEASUREMENTS.md` is
generated from the same data only after all three adapters measure
successfully. See the caveats section in `MEASUREMENTS.md` (cooperative sidecars
vs WASM hard sandbox, interpreter/wasmtime cold-start overhead, debug host
build, `/usr/bin/time -l` RSS method limitations, single-machine timing
variance). No numbers are hand-edited or fabricated.
