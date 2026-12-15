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

No model/endpoint/cost measurements are produced by this offline task; those
remain `DEFERRED_NO_ENDPOINT` per `phase3/eval/EVAL_PLAN.md`.
