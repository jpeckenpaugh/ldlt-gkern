# Phase 1 Conformance and Security Cases

This file is the normative checklist for the Phase 1 runner
(`phase1/conformance/run_conformance.py` or equivalent, Python 3.9 stdlib-only
system `python3`). Every case runs against all three production adapters
unless marked "host unit" or "fixture". Cases are deterministic given the
normalization rules in §1; no wall-clock timing is compared exactly except in
host unit tests.

## 0. Shared fixture setup

The runner creates a fresh temp directory per case (or shared read-only
fixture per group) under the system temp dir:

- `ws_clean/`: `git init -b main`, fixed author/committer env
  (`GIT_AUTHOR_NAME=t`, `GIT_AUTHOR_EMAIL=t@example.invalid`,
  `GIT_COMMITTER_NAME=t`, `GIT_COMMITTER_EMAIL=t@example.invalid`,
  `GIT_AUTHOR_DATE=2026-01-01T00:00:00Z`,
  `GIT_COMMITTER_DATE=2026-01-01T00:00:00Z`), file `a.txt` = `"one\n"`,
  committed. `git status --porcelain -b` = `"## main\n"`.
- `ws_dirty/`: copy of `ws_clean` plus `a.txt` = `"two\n"` (unstaged) and
  untracked `new.txt`. Status = `"## main\n M a.txt\n?? new.txt\n"`.
- `ws_nongit/`: directory `notrepo/` with one file, **no** `.git`; the runner
  sets `GIT_CEILING_DIRECTORIES=<parent of ws_nongit>` in the host process
  environment so git cannot walk up to an enclosing repository.
- `ws_many/`: `ws_clean` plus 200 untracked files `f-000.txt` .. `f-199.txt`
  each containing `"x\n"`. Full status is deterministic; used for budget
  truncation.
- `outside/`: sibling of the workspace containing `secret.txt`.
- `ws_symlink/`: `ws_clean` with symlink `escape -> <outside>`.
- `ws_stdin/`: clean repo used by the multi-exec fixture.

Policy fixtures (written as JSON files next to the temp workspace; workspace
is absolute):

- `default`: permissions `{"exec":["git"],"fs_read":[],"fs_write":[],"network":[]}`,
  limits `{init_timeout_ms:2000, invoke_timeout_ms:10000, exec_timeout_ms:5000,
  max_output_bytes:1048576, wasm_fuel:50000000, wasm_memory_bytes:16777216}`,
  `allowed_verbs:["git_status"]`.
- `no_git`: same but `permissions.exec = []`.
- `verb_denied`: same as default but `allowed_verbs:["git_diff"]`.
- `timeout_short`: default with `invoke_timeout_ms:250`, `exec_timeout_ms:250`.
- `exec_timeout`: default with `exec_timeout_ms:150`.
- `tiny_fuel`: default with `wasm_fuel: 1000` (WASM only; sidecars unaffected
  by fuel field).
- `small_output`: default with `max_output_bytes: 16`.

Descriptors: the three production descriptors produced by implementers
(`phase1/adapters/python_gitops/descriptor.json`,
`phase1/adapters/node_gitops/descriptor.json`,
`phase1/adapters/rust_gitops/descriptor.json`). Adapter ids:
`python-gitops`, `node-gitops`, `rust-gitops`.

Fixture adapters under `phase1/conformance/fixtures/` (implementers create;
not production; excluded from source-audit cases):

| fixture | purpose |
| :--- | :--- |
| `bad_argv/descriptor.json` + sidecar | valid manifest, `invoke` requests `host/exec` with `argv:["/bin/echo","x"]` (and a second case `["sh","-c","echo hi"]`); propagates host error |
| `bad_cwd/descriptor.json` + sidecar | valid manifest, requests `host/exec` with `argv:["git","status"]`, `cwd:"/"` and with relative `cwd:"../outside"`; propagates host error |
| `two_exec/descriptor.json` + sidecar | valid manifest; `invoke` performs two sequential `host/exec` calls (`git status --porcelain -b` twice in supplied path) and returns payload `{"available":true,"status":<first stdout>,"second_available":true}` |
| `denied_exec/descriptor.json` + sidecar | manifest `requested_permissions` all empty (so it passes validation under policy `no_git`), but `invoke` requests `host/exec` with `argv:["git","status","--porcelain","-b"]`; propagates callback error |
| `overreach_limit/descriptor.json` + sidecar | manifest requests `limits.max_output_bytes: 999999999`; invoke requests nothing |
| `slow_sidecar/descriptor.json` + sidecar | sleeps 5 s before answering `invoke` (never answers `manifest`? no — answers manifest/init normally, sleeps on invoke) |
| `forbidden_import/descriptor.json` + wasm | tiny guest importing `wasi_snapshot_preview1.fd_write` (or `env.foo`); built by implementers into `forbidden_import/guest.wasm` |
| `infinite_loop/descriptor.json` + wasm | guest with `loop {}` in `gkh_call`; used for fuel/epoch tests |

All host invocations for cases run with the repo root as cwd unless stated,
and `GIT_CEILING_DIRECTORIES` set as described. Each call captures stdout,
stderr, exit code; stdout must be exactly one line of JSON + `\n` for all
exit-0 cases.

## 1. Normalization and harness assertions

Before comparing any two envelopes/manifests, normalize a parsed JSON value:

1. **Paths**: replace any absolute occurrence of the workspace canonical path
   with `<WS>`; replace the temp case root with `<TMP>`; replace the repo root
   with `<REPO>`. Apply longest-prefix-first to every string value (not keys).
   Convert nothing else (paths in payloads/receipts use `/` on this platform).
2. **Timestamps**: keys `timestamp` and `started_at` -> `<TIMESTAMP>`; assert
   original matches `^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{6}\+00:00$`.
3. **Duration**: receipt `duration_ms` -> `<DURATION>`; assert it is an
   integer >= 0.
4. **Receipt hashes**: for every receipt in `provenance.commands`, **before**
   normalizing:
   - verify `sha256` is 64 lowercase hex and recompute
     `canonical_json(body_with_sha256_empty_and_prev_sha256_as_stored)` ->
     must equal `sha256`;
   - verify `prev_sha256 == ""` for the first receipt and equals the previous
     receipt's `sha256` for later receipts;
   - record `hash_valid: true` and `chain_valid: true` in a side assertions
     record.
   Then normalize `sha256` -> `<SHA256>` and `prev_sha256` -> `""` if empty
   else `<PREV>`.
5. **Error messages**: replace `error.message` with `<MSG>` after asserting it
   is a non-empty string; `error.code` and `error.target` are compared exactly.
   Payload `error` fields are **not** normalized (except paths per rule 1).
6. **Adapter identity**: for manifest parity, drop the `adapter` object and
   compare `verbs`, `requested_permissions`, `limits`; assert each manifest
   `adapter` equals `{id: descriptor.id, language: expected, transport:
   expected}` and `protocol_version == "gkh-adapter/1.0"`. For discovery
   catalogs, compare `verbs` and `requested_permissions` across adapters;
   keep `adapter_id/language/transport` per adapter.
7. **Envelope invariant checks** (every envelope, all cases):
   - schema shape per `schemas/response.schema.json`: exactly one of
     `payload` / `error`; `truncated` false => no `truncation_note`;
     `truncated` true => `truncation_note` present;
   - if `payload` present: `ok == ("error" !in payload)` and
     `token_estimate == estimate(payload)` (canonical compact JSON bytes // 4)
     and `estimate_method == "canonical compact JSON UTF-8 bytes // 4"`;
   - if `error` present: `ok == false`, `token_estimate == 0`,
     `truncated == false`;
   - `provenance.events` is an array; `provenance.adapter` has `id`,
     `language`, `transport`, `kind`; `provenance.workspace == <WS>` after
     normalization;
   - `budget` equals the requested budget (default 400).
8. **Exit code**: cases with `--args`/policy/descriptor valid expect exit 0
   even when `ok:false`. Cases marked `exit2` expect exit 2, empty stdout,
   non-empty stderr.

## 2. Case table

`E` = expected normalized envelope. "All 3" means run against
`python-gitops`, `node-gitops`, `rust-gitops`; normalized outputs must be
identical across all three except `adapter_id`, `provenance.adapter.id`, and
`provenance.adapter.language/transport/kind`.

### A. Manifest, discovery, parity

| id | adapter | action | expectation |
| :--- | :--- | :--- | :--- |
| `manifest-parity` | all 3 | host reads manifest (via `discover` and via host test; `discover` catalog is checked alongside) | normalized `verbs`, `requested_permissions`, `limits` are byte-identical across the 3 manifests; `verbs` keys == `["git_status"]`; verb content exactly §1.4 of PROTOCOL.md (summary, keywords, input_schema, output_schema, required_permissions); `requested_permissions` == `{"exec":["git"],"fs_read":[],"fs_write":[],"network":[]}`; `limits.max_output_bytes == 1048576`; adapter.id == descriptor id; language/transport match descriptor kind (python/stdio-jsonrpc, javascript/stdio-jsonrpc, rust/wasm-core) |
| `discover-full` | all 3 | `discover --adapter D --policy default.json` (no `--task`) | catalog matches `schemas/discovery.schema.json`; `filtered == false`; `verbs` length 1 with keys `name,summary,keywords,required_permissions,input_schema`; `token_estimate == estimate(catalog minus token_estimate)`; `token_estimate < estimate(full manifest)`; `estimate_method` exact; exit 0; one line |
| `discover-task-match` | all 3 | `discover ... --task "show git working tree changes"` | `filtered == true`; 1 verb `git_status`; `token_estimate` recomputed equals field |
| `discover-task-keyword` | all 3 | `discover ... --task "repository"` | `filtered == true`; 1 verb (keyword substring match) |
| `discover-task-nomatch` | all 3 | `discover ... --task "zzzqqq"` | `filtered == true`; fallback includes all verbs (1); tokens length <3 ignored (also test `--task "ab"` -> fallback) |
| `discover-bad-descriptor` | n/a | descriptor missing `id`, or `kind:"wasm"` with `command` | exit 2, stdout empty, stderr non-empty |
| `discover-bad-policy` | n/a | policy with `permissions.network:["example.com"]`, or `protocol_version:"gkh-adapter/0.9"`, or workspace nonexistent | exit 2, stdout empty |
| `version` | n/a | `gkh-adapter-host --version` | stdout exactly `gkh-adapter-host 0.1.0 (gkh-adapter/1.0)\n`, exit 0 |

### B. `git_status` semantics (all 3 adapters; expected envelopes identical)

| id | workspace / args | expectation |
| :--- | :--- | :--- |
| `git-clean` | `ws_clean`, `{}` (path defaults to `.`) | `ok:true`, `payload == {"available":true,"path":"<WS>","status":"## main\n"}`, `budget:400`, `truncated:false`, `token_estimate == estimate(payload)`, 1 receipt: `argv == ["git","status","--porcelain","-b"]`, `cwd == "<WS>"`, `returncode == 0`, `stdout == "## main\n"`, `stderr == ""`, `timed_out:false`, `stdin:""`, hashes/chain valid; `provenance.events == []`; adapter kind/language as expected |
| `git-clean-explicit-path` | `ws_clean`, `{"path":"."}` | byte-identical normalized E to `git-clean` |
| `git-dirty` | `ws_dirty`, `{"path":"."}` | `ok:true`, `payload == {"available":true,"path":"<WS>","status":"## main\n M a.txt\n?? new.txt\n"}`, 1 receipt with `stdout` equal to that status, hashes valid |
| `git-subdir` | `ws_dirty`, `{"path":"sub"}` where `sub/` is an existing directory inside ws with a file | payload.path == `<WS>/sub`; receipt.cwd == `<WS>/sub`; git finds repo in parent => `available:true` and status contains `?? sub/` (or `?? sub/` depending untracked dir); pin exact output via actual git run during fixture creation? **Expected:** compare normalized envelope to the Python oracle adapter run in the same workspace (all three identical), and assert `available == true` |
| `git-nongit` | `ws_nongit`, `{"path":"notrepo"}` | `ok:false` (payload has error), `payload.available == false`, `payload.status == ""`, `payload.path == "<WS>/notrepo"`, `payload.error` non-empty and contains `"not a git repository"` (case-insensitive), 1 receipt with `returncode == 128`, `stdout == ""`, stderr == payload.error, `timed_out:false`, hashes valid; `provenance.events == []` |
| `git-unknown-verb` | default, `--verb git_diff --args '{"path":"."}'` | exit 0; error envelope `ok:false`, `error.code == "UNKNOWN_VERB"`, `payload` absent, `token_estimate == 0`, `commands == []`, `events == []`; `verb == "git_diff"` |
| `git-invalid-args-type` | default, args `{"path": 3}` | error `INVALID_ARGS`; `payload` absent; `commands == []`; `verb == "git_status"` |
| `git-invalid-args-empty` | default, args `{"path":""}` | error `INVALID_ARGS` |
| `git-invalid-args-extra` | default, args `{"path":".","extra":1}` | error `INVALID_ARGS` |
| `git-invalid-args-array` | default, `--args '[]'` | CLI exit 2 (args not an object), stdout empty |
| `git-invalid-args-badjson` | default, `--args '{'` | exit 2, stdout empty |
| `git-path-not-found` | default, args `{"path":"does-not-exist"}` | error `PATH_NOT_FOUND`; `commands == []`; `events` maybe empty (not a policy denial; do not require) |
| `git-path-is-file` | `ws_clean`, args `{"path":"a.txt"}` | error `INVALID_ARGS`; `commands == []` |
| `git-path-outside-rel` | `ws_clean` inside a temp parent with sibling `outside/`, args `{"path":"../outside"}` | error `PATH_OUTSIDE_WORKSPACE`; `commands == []`; `events` contains exactly `{"type":"permission_denied","permission":"fs_read","target":"../outside","verb":"git_status","message":<nonempty>}` (message normalized `<MSG>`); exit 0 |
| `git-path-outside-abs` | same, args `{"path":"<abs outside>"}` | error `PATH_OUTSIDE_WORKSPACE`; event target is the raw absolute path (normalized `<TMP>/outside`); `commands == []` |
| `git-path-symlink-escape` | `ws_symlink`, args `{"path":"escape"}` | error `PATH_OUTSIDE_WORKSPACE`; event permission `fs_read`, target `"escape"`; `commands == []` |
| `git-exec-denied` | fixture `denied_exec` + `ws_clean` + policy `no_git` (manifest is valid/empty, callback asks for git) | exit 0; error `CAPABILITY_DENIED`; `error.target == "git"`; `commands == []`; `events == [{"type":"permission_denied","permission":"exec","target":"git","verb":"git_status","message":"<MSG>"}]`; MUST NOT be a payload with `available:false` (adapter propagates the callback denial) |
| `git-exec-denied-production` | all 3, `ws_clean`, policy `no_git` | manifest overreach at manifest validation: exit 0; error `CAPABILITY_DENIED`; `commands == []`; event permission `"exec"`, target `"git"` (production manifests request git, so this is caught before invoke; the broker callback path is covered by `git-exec-denied` and `bad-argv`) |
| `git-verb-denied` | `ws_clean`, policy `verb_denied` | exit 0; error `CAPABILITY_DENIED`; `error.target == "git_status"`; `commands == []`; event permission `"verb"`, target `"git_status"` |
| `git-manifest-overreach-limit` | fixture `overreach_limit` + default policy | error `CAPABILITY_DENIED` at manifest validation; event permission `"limits"`, target `"max_output_bytes"`; `commands == []`; adapter `invoke` never called |
| `git-initialize-version-mismatch` | fixture sidecar whose `initialize` rejects protocol version or returns wrong `protocol_version` | error `PROTOCOL_ERROR`; `commands == []`; exit 0 |
| `git-bad-adapter-id` | fixture manifest adapter.id != descriptor.id | error `PROTOCOL_ERROR`; `commands == []`; exit 0 |
| `git-unavailable-module` | descriptor with missing wasm module path | error `UNAVAILABLE` (module unreadable); `commands == []`; exit 0 |
| `git-unavailable-executable` | sidecar descriptor `command:["/nonexistent/bin"]` | error `UNAVAILABLE`; exit 0 |
| `git-missing-git-binary` | `ws_clean`, policy allows `git`, host run with `PATH` pointing to an empty directory | error `UNAVAILABLE` (brokered executable missing); `commands == []`; events empty; exit 0 |

### C. Budget and truncation (all 3 adapters; normalized E identical)

| id | action | expectation |
| :--- | :--- | :--- |
| `budget-large` | `ws_many`, `--budget 5000` | `truncated:false`, no `truncation_note`, `token_estimate == estimate(payload)`, `payload.status ==` full porcelain output, receipt.stdout == full output, receipt unchanged |
| `budget-truncates-status` | `ws_many`, `--budget 30` | `truncated:true`; `truncation_note == "payload exceeded budget=30 tokens (canonical compact JSON UTF-8 bytes // 4 — heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest."`; `payload.available == true`, `payload.path == "<WS>"`, `payload.error` absent, `payload.status` is a strict prefix of full status (halved zero or more times, final length > 0 when possible) and `len(payload.status) <= len(full)`; `token_estimate == estimate(payload)`; receipt.stdout == **full** untruncated status and receipt seal valid; 1 receipt |
| `budget-tiny-floor` | `ws_clean`, `--budget 1` | `truncated:true`; `truncation_note` present with `budget=1`; marker is never removed; `token_estimate == estimate(payload)`; receipt unchanged/full and valid |
| `budget-exact-boundary` | `ws_clean`, compute `B = estimate(untruncated payload)` by running with `--budget 5000`, then run with `--budget B` | `truncated:false` and payload identical to `git-clean`; run with `--budget B-1` (if B-1 >= 1) | either `truncated:true` with note or (if no list/string > thresholds could shrink) `truncated:false`; in both cases `token_estimate == estimate(payload)` |
| `budget-zero-cli` | `--budget 0` and `--budget 1000001` | exit 2, stdout empty |
| `budget-truncation-adapters-parity` | `ws_many`, `--budget 30`, all 3 | normalized payloads and receipts identical across adapters |

> Fixture path note: `ws_clean` for `budget-tiny-floor` is created with a canonical
> workspace path longer than 80 characters so the exact shrink algorithm has a
> string it can halve and sets `truncated:true`. `ws_many` for the status
> truncation cases uses a short canonical path so `payload.path` is not shortened
> before `payload.status`. Both workspaces are still real temporary git repos.

### D. Receipts, seal, hash chain

| id | type | expectation |
| :--- | :--- | :--- |
| `receipt-fields-seal` | all 3 (`git-clean`, `git-dirty`) | field set exactly `argv,cwd,returncode,stdout,stderr,started_at,duration_ms,timed_out,stdin,sha256,prev_sha256`; seal recomputation matches; `prev_sha256 == ""`; started_at before/equal timestamp, duration >= 0; independent cross-adapter: given identical receipt body fields (with `duration_ms` pinned and `started_at` pinned) the seal hash matches the Python oracle `CommandReceipt.seal()` test vector `receipt_seal_deterministic` (hash `166cf2a2...` for that fixture) — covered by host unit test |
| `receipt-chain-two-commands` | fixture `two_exec` on `ws_stdin` | envelope payload `available:true`, `status == "## main\n"`, `second_available:true`; 2 receipts; receipt[0].prev_sha256 == ""; receipt[1].prev_sha256 == receipt[0].sha256; both seals valid; each argv `["git","status","--porcelain","-b"]`; receipt chain resets per invocation (single-invoke CLI runs 2 receipts only) |
| `receipt-chain-reset-bench` | bench unit: host `bench` with N=3 on `ws_clean` | each invocation's envelope has first receipt `prev_sha256 == ""`; verify via host unit test or by comparing normalized envelopes to single invoke |
| `receipt-exec-timeout` | all 3, fixture repository not used: policy `exec_timeout` + host unit test with command `sleep 5` | host unit test: receipt `returncode == -1`, `timed_out == true`, stderr ends with `"\n[grounded-kernel] TIMEOUT after 0.15s; output above is partial."` (for exec_timeout_ms 150), seal valid; elapsed < 2 s; process group killed (no remaining child). All-3 CLI test: `git status` completes under 150 ms normally, so timeout is exercised only in host unit test + fixture adapter that requests an allowed `sleep` via a test policy |
| `receipt-stdin` | host unit test | host/exec with `stdin:"hello\n"` returns receipt with `stdin == "hello\n"` and child receives it (e.g. allow `cat` in unit-test policy; stdout == "hello\n"); seal valid |
| `receipt-missing-executable` | host unit test | host/exec allowed name absent from PATH -> JSON-RPC error `UNAVAILABLE`; no receipt; no event |
| `receipt-default-cwd` | host unit test | host/exec omitting cwd runs in canonical workspace; receipt.cwd == `<WS>` |

### E. WASM sandbox and limits

| id | type | expectation |
| :--- | :--- | :--- |
| `wasm-imports-clean` | runner static check | parse `src/lib.rs` built wasm binary import section (stdlib Python parser over wasm sections); imports must be exactly 4 functions in module `"gkh"`: `gkh_host_exec`, `gkh_host_handle_len`, `gkh_host_handle_read`, `gkh_host_handle_drop`; no `wasi_snapshot_preview1`, `wasi_unstable`, `env`, or other modules; export section contains `memory`, `alloc`, `dealloc`, `gkh_manifest`, `gkh_init`, `gkh_call` |
| `wasm-forbidden-import` | fixture `forbidden_import` + all policies | `invoke` yields error envelope `ADAPTER_ERROR` (message mentions forbidden import module/name), exit 0; no imports are called; `commands == []` |
| `wasm-no-wasi-linking` | runner | host binary/link test: guest instantiated without WASI linker; any module importing wasi fails with `ADAPTER_ERROR` (above); source of guest contains no `std::fs`, `std::net`, `std::process`, `wasi` strings (comments stripped) |
| `wasm-fuel-exhausted` | fixture `infinite_loop` + policy `tiny_fuel` | error envelope `LIMIT_EXCEEDED` (or `ADAPTER_ERROR`? **must be `LIMIT_EXCEEDED`** via fuel trap classification), exit 0, elapsed < 2 s; no host hang |
| `wasm-wall-timeout` | fixture `infinite_loop` + policy `invoke_timeout_ms:200, wasm_fuel:10000000000` | error envelope `TIMEOUT`, exit 0, elapsed < 3 s (epoch interruption) |
| `wasm-memory-limit` | fixture guest allocating > `wasm_memory_bytes` (`memory.grow` fails / abort trap) | error envelope `LIMIT_EXCEEDED` or `ADAPTER_ERROR`; runner asserts `ok:false`, exit 0, no host crash; implementer normalizes OOM trap to `LIMIT_EXCEEDED` where detectable, otherwise `ADAPTER_ERROR` |
| `wasm-no-fs-net` | host unit + source audit | production Rust guest `src/lib.rs` contains no `std::fs`, `std::net`, `std::process`, `std::env`, `File::`, `TcpStream`, `Command::`; and wasm has no such imports (covered by `wasm-imports-clean`) |

### F. Sidecar static source audit (cooperative sandboxing)

For each sidecar descriptor, read every file in `source_paths` (paths
resolved relative to descriptor dir). Strip comments and string literals?
**No — do not strip string literals** (banned APIs could be hidden in dynamic
`import()`/`require()`); strip only line/block comments conservatively. Fail
if any banned regex matches. Record `audit: pass` in the report.

| adapter | banned patterns (case-sensitive regex) |
| :--- | :--- |
| Python `adapter.py` | `\bimport\s+(subprocess|socket|urllib|http|ctypes|multiprocessing|pty|resource)\b`, `\bfrom\s+(subprocess|socket|urllib|http|ctypes|multiprocessing|pty)\b`, `\bos\.(system|popen|exec[lvpe]*|spawn[lvpe]*|fork|open)\b`, `\bopen\s*\(`, `\bexec\s*\(`, `\beval\s*\(`, `__import__\s*\(`, `\bcompile\s*\(`, `\binput\s*\(`. Allowed imports: `sys`, `json`, `os` (no banned os.* calls), `pathlib`, `typing`, `importlib` only for loading the gitops module, and `from grounded_kernel.plugins import gitops` (the adapter may prepend `grounded-kernel/src` via `sys.path.insert`). Assert the adapter source imports/calls `gitops.git_status` (control reuse). |
| Node `adapter.mjs` | `child_process`, `node:child_process`, `node:fs`, `from\s+['"]fs`, `require\s*\(\s*['"]fs`, `node:net`, `node:http`, `node:https`, `node:dgram`, `node:tls`, `node:worker_threads`, `node:vm`, `\bfetch\s*\(`, `Deno\.`, `Bun\.`, `process\.dlopen`, `process\.binding`, `eval\s*\(`, `new\s+Function`, `WebAssembly\.(instantiate|compile)`, `import\s*\(`. Allowed: no imports or `node:readline` only. Also assert production source does not spawn processes (`spawn`, `exec`, `execFile`, `fork` identifiers) and has no network APIs. |

Honest limit documented in README/PROTOCOL: audit cannot make a sidecar
sandbox; sidecars are cooperative processes and this is reported as such.

### G. Lifecycle, cancellation/timeout, bench

| id | type | expectation |
| :--- | :--- | :--- |
| `lifecycle-initialize-health` | host unit test using each production adapter (reuse a small test harness binary/API in host-rs) | after `manifest` validation, `initialize` returns `{ok:true, protocol_version, adapter_id}` matching descriptor; `health` returns `{ok:true, adapter_id}`; calling `invoke` before `initialize` on a fresh sidecar returns JSON-RPC error code `PROTOCOL_ERROR`; unknown method returns `-32601` -> host `PROTOCOL_ERROR`; `shutdown` returns `{ok:true}` and process exits within 200 ms with exit code 0 |
| `sidecar-id-collision` | fixture sidecar that replies with an integer request id or sends an integer callback id | host returns error `PROTOCOL_ERROR`; no hang; process killed; exit 0 |
| `sidecar-stdout-purity` | fixture sidecar that prints `hello\n` to stdout before manifest response | host returns error `PROTOCOL_ERROR` (parse/framing failure); logs may go to stderr without affecting protocol (production adapters emit nothing to stdout except JSON-RPC and may log to stderr) |
| `sidecar-invoke-timeout` | fixture `slow_sidecar` + policy `timeout_short` | exit 0; error `TIMEOUT`; `commands == []`; elapsed < 2 s; sidecar process no longer alive after CLI returns (check by fixture writing its pid to a temp file via stderr/log arg and runner probing `os.kill(pid,0)`) |
| `sidecar-exit-mid-invoke` | fixture sidecar exiting immediately after `initialize` | error `PROTOCOL_ERROR`; exit 0; elapsed < 2 s |
| `cli-invoke-timeout-produces-envelope` | production adapter with `timeout_short` (git status should still succeed within 250 ms; test is that normal call succeeds and bench/timing doesn't flake) | not required as timeout; documented as a host-enforced deadline checked via unit test |
| `cli-exit-codes` | `invoke` with invalid subcommand/flag, missing `--policy`, unreadable file | exit 2, stdout empty, stderr non-empty |
| `bench-shape` | all 3, `ws_clean`, `--iterations 5` | exit 0; one line JSON; `iterations == 5`; `len(invoke_ms) == 5`, `len(runs) == 5`; each `invoke_ms[i] >= 0`; summary fields `min_ms,max_ms,mean_ms,median_ms,p95_ms,total_ms` consistent within 0.01 of values computed from `invoke_ms`; `ok_count == 5`, `error_count == 0`; every run `ok:true,truncated:false,error_code:null`; `manifest_ms > 0`; `init_ms >= 0`; `shutdown_ms >= 0`; `adapter_id`, `verb` correct |
| `bench-persistent-reuse` | all 3, `ws_clean`, `--iterations 5` vs single invocation | normalized per-run result matches single `invoke` normalized envelope (only inspected via a host unit test or bench `runs` fields); host unit test asserts sidecar process spawned once (fixture sidecar counts spawns via pid file) and wasm instance created once (host instrumentation counter); `bench` with `--iterations 0` or >10000 exits 2 |
| `bench-per-iteration-envelope` | host unit test | `bench` internally reuses same manifest/initialize (called once) and invokes N times; sidecar never needs re-initialize |
| `cancel-notification` | host unit test (optional for G1) | host sends `cancel` notification; adapter ignores or aborts; host still enforces deadline; no protocol corruption |

### H. Packaging / offline build

| id | expectation |
| :--- | :--- |
| `host-build-offline` | `cd phase1/host-rs && cargo build --offline` succeeds; binary at `target/debug/gkh-adapter-host`; `wasmtime = "=27.0.0"` pinned in `Cargo.toml` and `Cargo.lock` |
| `guest-build-offline` | `cd phase1/adapters/rust_gitops && cargo build --release --target wasm32-unknown-unknown --offline` produces `target/wasm32-unknown-unknown/release/gkh_gitops.wasm` |
| `no-shell-git` | source audit of host: no `sh -c`, `bash -c`, `Command::new("sh")`; sidecar adapters never execute git directly (audited above) |
| `submodule-clean` | `git -C grounded-kernel status --porcelain` empty before/after conformance run |

## 3. G1 exit checklist

- Cases A–H pass for all 3 adapters (except cases explicitly marked host unit
  or fixture; host unit tests run via `cargo test --offline`).
- Receipt seals recomputed and chain-valid in every case that produces
  receipts; no unprompted exec path exists in sidecar/guest source audits.
- Manifest/discovery verb parity across all three; `git_status` normalized
  payloads identical on clean, dirty, non-git, and denied cases.
- Offline builds succeed; `--version`, `discover`, `invoke`, `bench` match
  exit-code contract.
- Timing benchmark artifact records manifest/init/invoke latencies per adapter
  and token sizes (informational, not pass/fail except shape).
