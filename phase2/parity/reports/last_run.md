# Phase 2 Parity Report

- Schema: `gkh-parity-report/1.0`
- Generated: `2026-12-15T01:15:43.198851+00:00`
- Oracle Python: `/Users/jarad/git/ldlt-gkern/grounded-kernel/.venv/bin/python`
- Rust binary: `/Users/jarad/git/ldlt-gkern/phase2/core-rs/target/debug/gkh-core-rs`
- Summary: total=34 passed=34 failed=0 harness_errors=0

| Scenario | Status | Divergences | Seal invalid | Exit (oracle/rust) | First divergence path | Details |
| :--- | :--- | ---: | ---: | :--- | :--- | :--- |
| context_archive_rejected_recall_inspect | PASS | 0 | 0 | 0/0 |  |  |
| context_compile_full_vs_pruned | PASS | 0 | 0 | 0/0 |  |  |
| context_kernel_wrappers | PASS | 0 | 0 | 0/0 |  |  |
| context_merge_export_roundtrip | PASS | 0 | 0 | 0/0 |  |  |
| context_negative_errors | PASS | 0 | 0 | 0/0 |  |  |
| full_vertical_slice_mixed | PASS | 0 | 0 | 0/0 |  |  |
| ledger_append_verify_local_first_digest | PASS | 0 | 0 | 0/0 |  |  |
| ledger_corrupt_gap_linkage | PASS | 0 | 0 | 0/0 |  |  |
| ledger_hash_contract | PASS | 0 | 0 | 0/0 |  |  |
| ledger_tamper_verify | PASS | 0 | 0 | 0/0 |  |  |
| plugin_ci_pass_fail_logs | PASS | 0 | 0 | 0/0 |  |  |
| plugin_errors_and_isolation | PASS | 0 | 0 | 0/0 |  |  |
| plugin_gitops_negative_budget_errors | PASS | 0 | 0 | 0/0 |  |  |
| plugin_gitops_parity | PASS | 0 | 0 | 0/0 |  |  |
| plugin_listing_manifest_parity | PASS | 0 | 0 | 0/0 |  |  |
| plugin_repomap_map_repo | PASS | 0 | 0 | 0/0 |  |  |
| receipts_run_missing_exec | PASS | 0 | 0 | 0/0 |  |  |
| receipts_run_success_stdin_exit | PASS | 0 | 0 | 0/0 |  |  |
| receipts_run_timeout | PASS | 0 | 0 | 0/0 |  |  |
| receipts_seal_chain | PASS | 0 | 0 | 0/0 |  |  |
| responses_budget_truncation | PASS | 0 | 0 | 0/0 |  |  |
| responses_provenance_validation | PASS | 0 | 0 | 0/0 |  |  |
| verb_audit_banned_fail_and_diff_scope | PASS | 0 | 0 | 0/0 |  |  |
| verb_audit_inconclusive_and_validation | PASS | 0 | 0 | 0/0 |  |  |
| verb_audit_pass_claims | PASS | 0 | 0 | 0/0 |  |  |
| verb_audit_test_fail_claims | PASS | 0 | 0 | 0/0 |  |  |
| verb_exec_string_array_timeout_tail | PASS | 0 | 0 | 0/0 |  |  |
| verb_patch_edit_fuzzy_hints | PASS | 0 | 0 | 0/0 |  |  |
| verb_read_budget_truncation | PASS | 0 | 0 | 0/0 |  |  |
| verb_read_cache_saturation_negative | PASS | 0 | 0 | 0/0 |  |  |
| verb_read_write_patch_edit_success | PASS | 0 | 0 | 0/0 |  |  |
| verb_search_hits_misses_saturation | PASS | 0 | 0 | 0/0 |  |  |
| verb_status_contract | PASS | 0 | 0 | 0/0 |  |  |
| verb_write_patch_edit_negative_containment | PASS | 0 | 0 | 0/0 |  |  |
