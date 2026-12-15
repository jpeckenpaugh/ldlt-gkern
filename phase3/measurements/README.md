# Phase 3 measurements

`measure.py` runs **real** host processes (no LLM/network calls) and writes
`latest.json` + `latest.md`:

- host startup wall time and peak RSS (`host --version`);
- per-language (JavaScript/Python) single `k.status()` invoke wall latency and
  aggregate process-tree peak RSS via `ps` sampling;
- extraction CLI wall latency and method;
- observation-token/output-byte overhead from the real result `totals`;
- frozen prompt token/size parity (repository `ceil(chars/4)` heuristic; real
  model tokenizer is unavailable until an endpoint exists);
- the latest conformance/security report summary.

Commands (from repo root):

```bash
/usr/bin/python3 phase3/measurements/measure.py --build --repeats 5 \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes
```

If the host/runtimes are missing, the report is written with `status: PENDING`
and null metrics (exit 2); it never fabricates numbers. `PARTIAL` means the host
measurements exist but the latest conformance report is missing or not green;
`pending_fields` records exactly which field is unavailable. `measure.py` exits
non-zero only when core host measurements failed or are pending.

Static scenario inputs live in `cases/` and can be re-run manually with
`gkh-code-mode-host run --input ...`.

## Sustained-load soak mode (`--soak`)

`measure.py --soak` runs the JavaScript execute (`measure_js_status.json`),
Python execute (`measure_py_status.json`), and JavaScript extraction
(`extract_js.txt`) cases sequentially for `N` iterations each (default `20`,
configurable via `--soak-iterations N`) and writes structured results to
`soak.json` (or `--soak-out <path>` for CI smoke runs so `soak.json` and
`latest.json` are not clobbered).

```bash
/usr/bin/python3 phase3/measurements/measure.py --soak --soak-iterations 20 \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes
```

What `soak.json` (`gkh-phase3-soak/1.0`) records:
- per-iteration `wall_ms`, `peak_rss_kb`, `returncode`, `ok`, and `timed_out`;
- per-case aggregates (`min`/`median`/`p95`/`mean`/`max` wall time, peak RSS
  stats, `rss_drift_ratio` comparing last-quartile vs. first-quartile median
  RSS when `ps` sampling is available, `ok_count`, `failure_count`,
  `timeout_count`);
- run totals (`total_runs`, `total_ok`, `total_failures`, `total_timeouts`,
  `memory_high_water_kb`, `rusage_children_maxrss_kb`) and host/platform
  metadata.

**Methodology & caveats:** Raw `wall_ms` depends on local CPU/OS load and
should not be compared across different machines. The machine-independent
stability invariants asserted by soak runs are `total_failures == 0`,
`total_timeouts == 0`, and bounded memory high-water across iterations.
`measure.py --soak` exits `0` only when all iterations succeed with zero
timeouts, `1` on any failure/timeout, and `2` if host/runtimes are pending.

No model/endpoint/cost measurements are produced by this offline task; those
remain `DEFERRED_NO_ENDPOINT` per `phase3/eval/EVAL_PLAN.md`.
