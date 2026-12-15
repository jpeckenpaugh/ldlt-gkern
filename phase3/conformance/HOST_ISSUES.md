# Host/runtime integration status

**No open host/runtime issues.** The Phase 3 conformance harness is green:
`58/58` cases pass, `0` failed, `0` pending; oracle `19/19`; `grounded-kernel`
clean before/after.

## Reconciled receipt semantics

The PM reconciliation clarified that Phase 2 responses are exact and may carry
legitimately unsealed in-process receipts:

- `responses[].provenance.commands[]`: `sha256==""` and `prev_sha256==""` is a
  valid Phase 2 in-process `read`/`write`/`patch`/`edit` receipt; sealed
  receipts (exec/search/audit/...) are independently recomputed. Response
  receipts are never modified or required to be sealed by the harness.
- Step `receipts[]` and totals: sealed audit copies are independently derived
  from each response command (empty seals are sealed with the Phase 2 rule and
  `prev_sha256=""`; non-empty seals are preserved), deduplicated by sealed
  sha256 in first-occurrence order, and compared exactly. Every step receipt
  must carry a valid seal.

Regression coverage: `phase3/conformance/test_seals.py` (mixed sealed/unsealed,
distinct empty receipts, dedup by sealed sha, tamper detection, unsealed step
copy rejection, normalization preservation).

## Previously observed and now fixed by the host/runtime implementer

- snapshot is wrapped as `snapshot.workspace_files` per schema;
- Python response view supports attribute access (`r.payload`) while remaining
  mapping-like;
- dynamic `import()` / `fetch` are contained without crashing the runner;
- `k.status()` default code-mode budget is `1200`, exposing all 65
  `verbs_available` (D-P3-02);
- step receipts are sealed audit copies with correct dedup; response receipts
  remain exact Phase 2 objects.
