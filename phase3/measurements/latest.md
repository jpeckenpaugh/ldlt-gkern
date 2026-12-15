# Phase 3 measurements

Generated: 2026-12-15T02:24:48Z

Status: **COMPLETE**

## Environment

- host: `/Users/jarad/git/ldlt-gkern/phase3/host-rs/target/debug/gkh-code-mode-host`
- node: `/Users/jarad/.nvm/versions/node/v26.12.0/bin/node`
- python: `/Users/jarad/git/ldlt-gkern/grounded-kernel/.venv/bin/python`
- runtimes_dir: `/Users/jarad/git/ldlt-gkern/phase3/runtimes`
- host version: `gkh-code-mode-host 0.1.0 (gkh-codemode/1.0)`
- node: `v26.12.0`
- python: `Python 3.15.0`

## Startup

- `host --version` wall ms: min 17.0 / median 17.0 / max 19.0

## Per-language invoke latency / RSS

| language | wall ms median | peak RSS MB median | observation tokens | output bytes |
| :--- | ---: | ---: | ---: | ---: |
| javascript | 54.0 | 62.0 | 651 | 5 |
| python | 38.0 | 24.9 | 651 | 5 |

## Extraction CLI overhead

- wall ms median: 39.0
- methods: ['fence_language', 'fence_language', 'fence_language', 'fence_language', 'fence_language']

## Prompt sizes/token parity

```json
{
  "javascript_tokens_median": 727,
  "max_delta_tokens": 1,
  "primary_tasks": 11,
  "python_tokens_median": 726,
  "real_tokenizer_status": "UNAVAILABLE_NO_MODEL_TOKENIZER",
  "status": "PASS",
  "template_sha256": "fbe4109723f0ffdbec0596399073062a4980decf7a235e4870762ce7852b35ab",
  "tokenizer": "ceil(chars/4) repo heuristic"
}
```

## Conformance/security

```json
{
  "generated_at": "2026-12-15T02:24:27Z",
  "green": true,
  "node_permission_network_informational": "rc=0 stdout='NET_ERR:ERR_ACCESS_DENIED' stderr=''",
  "security": {
    "host_source_audit": {
      "ok": true,
      "status": null
    },
    "host_stdout_purity_probe": {
      "ok": null,
      "status": null
    },
    "node_permission_probe": {
      "ok": null,
      "status": null
    },
    "runtime_source_audit": {
      "ok": true,
      "status": null
    }
  },
  "status": "COMPLETE",
  "totals": {
    "failed": 0,
    "passed": 58,
    "pending": 0,
    "skipped": 0,
    "total": 58
  }
}
```

## Commands

- `cargo build --locked --offline (optional --build)`
- `/Users/jarad/git/ldlt-gkern/phase3/host-rs/target/debug/gkh-code-mode-host --version`
- `/Users/jarad/git/ldlt-gkern/phase3/host-rs/target/debug/gkh-code-mode-host run --input phase3/measurements/cases/measure_{js,py}_status.json ...`
- `/Users/jarad/git/ldlt-gkern/phase3/host-rs/target/debug/gkh-code-mode-host extract --language javascript --input phase3/measurements/cases/extract_js.txt`
