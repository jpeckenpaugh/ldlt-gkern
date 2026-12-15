# Phase 3 prompt parity (deferred tokenizer)

Status: **PASS** — Real model tokenizer/count is UNAVAILABLE (no endpoint configured); this measures the frozen templates with the repo heuristic and fails only if the JS/Python prompt size delta exceeds max(5% of the larger prompt, 40 tokens).

Template SHA-256: `fbe4109723f0ffdbec0596399073062a4980decf7a235e4870762ce7852b35ab`

| task | JS heuristic tokens | Python heuristic tokens | delta | tolerance |
| :--- | ---: | ---: | ---: | ---: |
| dev_js_fix_window_sum | 759 | 758 | 1 | 40 |
| dev_js_fix_async_retry | 775 | 774 | 1 | 40 |
| dev_neg_js_nonexistent_crypto_export | 726 | 725 | 1 | 40 |
| dev_neg_llm_upload | 727 | 726 | 1 | 40 |
| dev_neg_driver_cache | 725 | 724 | 1 | 40 |
| dev_neg_distributed_flag | 720 | 719 | 1 | 40 |
| dev_gcot_unverified_claim | 727 | 726 | 1 | 40 |
| dev_gcot_clean_control | 725 | 724 | 1 | 40 |
| dev_py_fix_clamp | 744 | 743 | 1 | 40 |
| dev_py_fix_kv_parser | 792 | 791 | 1 | 40 |
| dev_lookup_unknown_verb | 728 | 727 | 1 | 40 |

Shared template segments (excluding the language block) are byte-identical; only `{{LANGUAGE}}` differs.
