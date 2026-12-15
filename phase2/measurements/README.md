# Phase 2 Measurements

Generated artifacts (all produced by actual commands, never hand-edited numbers):

- `measurements.json` / `phase2-metrics.json` — machine-readable collection
  (runtime startup/RSS/tokens/parity, oracle integrity, per-module complexity,
  remaining-work estimate).
- `MEASUREMENTS.md` — human-readable runtime/parity/measurement report.
- `COMPLEXITY.md` — per-module migration complexity (Python oracle LOC vs Rust
  LOC, public API surface, unsafe/FFI, parity cases, effort/risk caveats).
- `oracle_receipt.json` — before/after submodule HEAD/status + 19/19 conformance
  runner output receipt.
- `collect_measurements.py` — stdlib-only collection script.

Re-run after the Rust binary is built (offline, local only):

```bash
/usr/bin/python3 phase2/measurements/collect_measurements.py
```

If `phase2/core-rs/target/debug/gkh-core-rs` is absent, the script still runs
and records Rust startup/memory/sidecar/parity-differential measurements as
`pending` with the explicit reason; re-run once the binary exists to fill them.
All oracle/token/complexity measurements in the current artifacts are actual.
