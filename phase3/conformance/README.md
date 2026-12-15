# Phase 3 conformance & security harness

`run_conformance.py` executes the real Rust host (no LLM/network,
stdlib-only system Python 3.9+) against `cases/C01..C58` and
`extract_vectors.json`, then:

- validates every input/result/extract artifact against
  `phase3/schemas/*.json` (minimal stdlib draft-2020-12 subset validator);
- independently recomputes every sealed receipt `sha256`/`prev_sha256` chain
  with `hashlib`; response commands stay exact Phase 2 (empty in-process
  read/write/patch/edit seals are valid), while step `receipts[]` are verified
  as sealed audit copies in first-occurrence dedup/order; response token
  estimates, console/output-byte totals and snapshots are checked too;
- normalizes only contract-volatile fields (`<TMP>`, `<TIMESTAMP>`,
  `<DURATION>`, sealed hashes) and compares CASES.md expectations, including
  normalized JS/Python paired parity for C01–C16, C17/C18, C19/C20;
- runs real Node `--permission` probes (C49) and verifies the Python
  restricted-globals behavior, vm escape containment, plugin rejection,
  stdout protocol purity, no orphan processes, and no leftover temp dirs;
- audits runner/host sources for forbidden capability paths, records honest
  Node `vm` / Python non-sandbox caveats in the report.

Usage (from repo root):

```bash
python3 phase3/conformance/run_conformance.py --all \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes
```

Exit 0 only when all 58 required cases pass and no seal/protocol/preflight
gate failed; exit 1 on failures; exit 2 while the host/runtimes are unavailable
(pending is always reported honestly, never as a pass). Reports are written to
`reports/last_run.json` and `reports/last_run.txt`; raw result/extract
artifacts go under `reports/artifacts/<run>/`. Fixture/harness temp dirs live
under `reports/.tmp` and are removed after each run.

Useful debug flags: `--case C32`, `--skip-build`, `--skip-oracle`,
`--build`, `--output-dir <path>`.

Receipt seal regression tests (reconciled Phase 2 response vs sealed step audit
copies):

```bash
/usr/bin/python3 phase3/conformance/test_seals.py -v
```
