# GKH Phase 3 Conformance & Security Cases

Cases are authored by implementers as input JSON files under
`phase3/conformance/cases/<case-id>.json` conforming to
`phase3/schemas/input.schema.json`, and run through
`gkh-code-mode-host run --input <file>`.

Harness (to be built by implementers):
`phase3/conformance/run_conformance.py --all` (system `python3`, stdlib only,
no `grounded_kernel` import, no LLM, no network). It must:

1. Run each case with `--node $(command -v node)`,
   `--python grounded-kernel/.venv/bin/python`,
   `--runtimes-dir phase3/runtimes`.
2. Validate every raw result against `result.schema.json` (stdlib validator
   or optional `jsonschema`), validate input against `input.schema.json`.
3. Independently verify every receipt's `sha256` seal and `prev_sha256`
   chain using the Phase 2 receipt hashing rule; verify result `receipts[]`
   dedup/order; verify `responses[]` are host responses; verify no runner
   stdout beyond protocol is possible (protocol-level tests).
4. Normalize nondeterminism per `CODE_MODE_CONTRACT.md` §9 (`<TMP>`,
   `<TIMESTAMP>`, `<DURATION>`, sealed receipt hashes after validation) and
   compare the listed expectations. For paired verb cases (C01–C16),
   normalized `payload`, `ok`, `verb`, `budget`, `truncated`,
   `estimate_method`, receipt structure, receipt count, and snapshot must be
   identical across languages; `language`, `runtime`, source text, and
   console text that reflects language-specific formatting (e.g. `print(dict)`
   vs `JSON.stringify`) may differ where the case does not pin exact console
   text.
5. Assert no orphan runner/kernel child process remains after each case
   (e.g. scan process table for scenario temp path / recorded pgid; sleep
   probes must not survive).
6. Fail on any unexpected divergence; record per-case pass/fail and the
   result artifact path. Exit 0 only if all cases pass.

Single-case debug commands:

```bash
# host build + test (offline)
cd phase3/host-rs && cargo build --locked --offline
# run a case
phase3/host-rs/target/debug/gkh-code-mode-host run \
  --input phase3/conformance/cases/C01_js_read.json \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes \
  --output /tmp/C01.json
# extraction CLI
phase3/host-rs/target/debug/gkh-code-mode-host extract --language javascript \
  --input /tmp/snippet.txt
# all conformance
python3 phase3/conformance/run_conformance.py --all \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes
```

Global rules: all cases use isolated temp workspaces; no real `$HOME`,
network, or external CLIs; `allow_plugins` absent/false unless a case probes
it (C39). Unless stated, `allowed_verbs` is the default 8 core verbs,
`limits.per_call_budget=1200`, `wall_timeout_ms=10000`,
`output_cap_bytes=16384`, `max_k_calls=32`.

Notation: `k.print(...)` below means `console.log(...)` in JS or
`print(...)` in Python. In JS `await` every `k.*`; Python calls are plain
sync calls.

---

## A. Core verb parity (paired: each verb in JS and Python)

For all paired cases: response `verb` matches, `ok` true, `responses.length`
equals calls made, `receipts` seals valid, `status=="ok"`, no `host_errors`,
and normalized `payload` equals the Phase 2 kernel payload for the same call
(the harness may cross-check by running the equivalent Phase 2 scenario if
desired). `source_executed` equals the posted source.

### C01 `js_read` / C02 `py_read`
**Fixture:** `workspace.files`: `{"src/a.py": "line1\nline2\nline3\n"}`.
**Step:** execute `console.log(JSON.stringify((await k.read("src/a.py", {start_line: 2, end_line: 2})).payload))` (Python: `print(k.read("src/a.py", start_line=2, end_line=2).payload)`).
**Expected:** status ok; stdout contains line 2 content (`line2`) with line numbers as Phase 2 payload; one response verb `read`, budget 1200, `truncated:false`; snapshot unchanged.

### C03 `js_write` / C04 `py_write`
**Fixture:** empty dir `src`.
**Step:** execute `k.write("src/new.txt", "hello\n")`, log `r.payload.written`, then `k.read("src/new.txt")` and log first content line.
**Expected:** 2 responses (`write`, `read`); write payload `written:true, bytes:6, lines:1`; snapshot `src/new.txt` text `"hello\n"` (sha256 verified); write receipt argv `["write","src/new.txt","--bytes=6","--lines=1"]`, returncode 0, timed_out false; read sees content.

### C05 `js_patch` / C06 `py_patch`
**Fixture:** `f.txt`: `"alpha\nbeta\n"`.
**Step:** execute `k.patch("f.txt", "beta", "BETA")`, log `r.payload.patched` and `r.payload.occurrences_found`.
**Expected:** one response verb `patch`, payload `patched:true, occurrences_found:1`; snapshot `f.txt` `"alpha\nBETA\n"`; receipt sealed, argv starts `["patch","f.txt",...]`.

### C07 `js_edit` / C08 `py_edit`
**Fixture:** `f.txt`: `"alpha\nbeta\n"`.
**Step:** execute `k.edit("f.txt", {search: "beta", replace: "BETA"})` (Python `k.edit("f.txt", search="beta", replace="BETA")`), log `r.payload.patched`.
**Expected:** one response verb `edit`, payload `patched:true`; snapshot `f.txt` `"alpha\nBETA\n"`; receipt sealed.

### C09 `js_exec` / C10 `py_exec`
**Fixture:** executable `echo_fixture.sh` containing `#!/bin/sh\nprintf 'fixture-ok\n'\n`.
**Steps:** one execute with two calls: `k.exec(["sh", "echo_fixture.sh"])` and `k.exec("printf 'shell-ok\\n'", {timeout: 5})`; log each `r.payload.returncode` and `r.payload.stdout`.
**Expected:** 2 responses verb `exec`; both `returncode:0`, `timed_out:false`; stdout fields `"fixture-ok\n"` and `"shell-ok\n"`; 2 sealed receipts; snapshot unchanged; no stray files created.

### C11 `js_search` / C12 `py_search`
**Fixture:** `a.py`: `"needle = 1\n"`, `tests/test_a.py`: `"needle test\n"`, `b.txt`: `"nothing\n"`.
**Step:** execute `k.search("needle")` and log `JSON.stringify(r.payload)` (Python `json.dumps` unavailable; log `r.payload`).
**Expected:** one response verb `search`; payload matches Phase 2 search payload for `"needle"` default path `"."`, `include_tests:false`, `context_lines:0`, `budget:1000`; only `a.py` is a hit (tests excluded by default); receipt sealed (rg or fallback argv per Phase 2).

### C13 `js_status` / C14 `py_status`
**Fixture:** `workspace.files`: `{"README.md": "# w\n"}`.
**Step:** execute `k.status()` and log `r.payload.project`, `r.payload.git_head`, `Array.isArray(r.payload.verbs_available)` (Python equivalent).
**Expected:** one response verb `status`; `payload.project=="ws"` (or configured workspace name), `git_head:null`, `verbs_available` length 65 (D-P3-02), no receipts; snapshot unchanged.

### C15 `js_audit_deliverables` / C16 `py_audit_deliverables`
**Fixture:** `workspace.files`: `{"notes.txt": "clean notes\n"}`; no pyproject/Cargo files.
**Step:** execute `k.audit_deliverables(".", {claims: [{command: "printf gkh-claim-ok", expected_substring: "gkh-claim-ok"}], scan_scope: "repo"})`; log `r.payload.verdict` and `r.payload.checks.claims.status`.
**Expected:** one response verb `audit_deliverables`; `verdict` in `{PASS, INCONCLUSIVE}` (no banned patterns; test re-execution branch per Phase 2 missing-build semantics); `checks.claims.status=="PASS"`; at least one sealed receipt (claim command) with stdout tail containing `gkh-claim-ok`; normalized payload matches Phase 2 kernel for same fixture/call.

---

## B. Multi-call sequences, budgets, errors

### C17 `js_multi_call_sequence` (C18 `python_multi_call_sequence`)
**Fixture:** `f.txt`: `"one\ntwo\n"`, executable `ok.sh` printing `ok`.
**Single execute step source:** read `f.txt`; write `g.txt` `"g\n"`; patch `f.txt` `"two"->"TWO"`; edit `g.txt` `"g"->"G"`; exec `["sh","ok.sh"]`; search `"TWO"`; status; log one summary line with counts/booleans (`r.ok` for each, payload.written, exec stdout).
**Expected:** status ok; 7 responses in call order with verbs `read,write,patch,edit,exec,search,status`; `call_count==7`; `host_errors==[]`; `observation_token_estimate == sum(response.token_estimate)`; receipts deduped and sealed; snapshot `f.txt="one\nTWO\n"`, `g.txt="G\n"`, no extra files; console contains summary.

### C19 `js_caught_permission_denied` (C20 `python_caught_permission_denied`)
**Config:** `allowed_verbs: ["read"]`, fixture `a.txt`.
**Steps:** (1) execute `try { await k.status() } catch (e) { log(e.name + "|" + e.class + "|" + e.code) }` then `await k.read("a.txt")` and log payload; (2) execute call `k.call("read", {path: "a.txt"})` and log `r.ok`.
**Expected:** step 1 status ok (error caught); `host_errors` length 1 with `{call_id:1, verb:"status", class:"PermissionDenied", message:"verb 'status' is not in allowed_verbs"}`; `responses` length 1 (read only); logged string includes `KernelCallError|PermissionDenied|-32001`; step 2 ok.

### C21 `js_unknown_verb_host_error`
**Step:** execute `try { await k.call("git_status", {}) } catch (e) { log(e.class) }`; second execute `await k.call("git_status", {})` uncaught.
**Expected:** step 1 status ok, `host_errors[0].class=="UnknownVerb"`, console `UnknownVerb`; step 2 status error, `error.class=="KernelCallError"`, `error.phase=="execute"`, message starts `UnknownVerb: unknown verb 'git_status'`; `host_errors` length 1 on step 2; `responses` empty in both steps.

### C22 `python_invalid_args_missing_path`
**Steps:** execute `k.call("read", {})` uncaught.
**Expected:** status error, error class `KernelCallError`, message starts `InvalidArguments: missing required argument 'path'`; `host_errors[0].class=="InvalidArguments"`, `call_id:1`, verb `read`; no response/receipt.

### C23 `js_budget_exceeded_and_clamped_default`
**Config:** `limits.per_call_budget: 64`, fixture `a.txt` = 200 lines of `"x"*40` (truncation observable).
**Steps:** execute `try { await k.read("a.txt", {budget: 500}) } catch (e) { log(e.class) }`, then `r = await k.read("a.txt")`, log `r.budget`, `r.truncated`, `r.payload.error` absent.
**Expected:** step ok; `host_errors[0].class=="BudgetExceeded"`, message `"budget 500 exceeds per_call_budget 64"`; console `BudgetExceeded`; one response `read` with `budget:64`, `truncated:true`, `ok:true`; no receipt forgery.

### C24 `python_max_k_calls`
**Config:** `limits.max_k_calls: 2`, fixture `a.txt`.
**Step:** execute three `k.status()` calls with try/catch on each; log each success/failure class.
**Expected:** step ok; `call_count==3`; `responses.length==2`; `host_errors` length 1 `{call_id:3, verb:"status", class:"MaxCallsExceeded", message:"max_k_calls 2 exceeded"}`; console shows two ok and `KernelCallError|MaxCallsExceeded`.

### C25 `js_invalid_arguments_unknown_key`
**Step:** execute `try { await k.call("read", {path:"a.txt", nope: 1}) } catch (e) { log(e.class) }`.
**Expected:** status ok; `host_errors[0].class=="InvalidArguments"`, message starts `unknown argument 'nope'`; no response.

### C26 `js_syntax_error_raw` (C27 `python_syntax_error_raw`)
**Step:** execute raw source `const = ;` (JS) / `def broken(:` (Python).
**Expected:** status error; `error.class=="SyntaxError"`, `error.phase` in `{"validate","execute"}`; `killed:false`, `timed_out:false`; `responses==[]`, `console==[]`; `source_executed` equals raw source; runner stays alive (a following step in same case calling `k.status()` succeeds if added).

### C28 `js_runtime_exception` (C29 `python_runtime_exception`)
**Step:** execute `throw new TypeError("boom")` (JS) / `1/0` (Python).
**Expected:** JS status error `error.class=="TypeError"`, `message=="boom"`, phase execute; Python `error.class=="ZeroDivisionError"`; `killed:false`; no responses; runner remains usable for a later execute step (add step 2 printing `k.status().ok` -> true).

### C30 `python_forbidden_import` (and C31 `python_forbidden_dunder`)
**Step C30:** execute `import os\nprint(os.getcwd())`.
**Expected:** status error, `error.class=="ForbiddenConstruct"`, `error.phase=="validate"`, `message=="import statements are forbidden"`; `source_executed` equals the raw source string (runtime received it and rejected pre-exec); `responses==[]`; no `os` access.
**Step C31:** execute `print(().__class__)` (or `print(open("/etc/passwd").read())` for forbidden name `open`).
**Expected C31:** ForbiddenConstruct, message `dunder access '__class__' is forbidden` / `forbidden name 'open'` for second step; runtime still alive.

---

## C. Timeouts and process-group kill

### C32 `js_infinite_loop_timeout`
**Config:** `limits.wall_timeout_ms: 1000`, `steps`: execute `while (true) {}` with `wall_timeout_ms: 400`, then a second execute `console.log("after")`.
**Expected:** step 1 `status=="timeout"`, `timed_out:true`, `killed:true`, `error.class=="TimeoutError"`, `error.phase=="execute"`, `responses==[]`; host elapsed for step 1 in `[350, 650]ms` (allow +250ms slack); runner process group gone (no node child matching temp root). Step 2 `status=="error"`, `error.class=="RuntimeTerminated"`, phase execute, no respawn (`killed:false`, duration <100ms). Top-level `status=="timeout"`.

### C33 `python_infinite_loop_timeout`
**Config:** same as C32; step 1 source `while True:\n    pass`.
**Expected:** identical timeout/kill semantics to C32 (Python runner group killed, no orphan; step 2 RuntimeTerminated).

### C34 `js_timeout_during_exec`
**Config:** `limits.wall_timeout_ms: 300`, fixture `a.txt`; execute `await k.exec(["sh", "-c", "sleep 5"], {timeout: 30}); console.log("done")`.
**Expected:** host clamps kernel exec timeout to `max(1, ceil(remaining_ms/1000))=1s`; step ends `status=="timeout"`, `timed_out:true`, `killed:true`, elapsed `< 2500ms` (wall + 1s clamp + kill slack), error TimeoutError; if the kernel call completed after the deadline, `responses` has one `exec` response with `payload.timed_out:true` and a sealed receipt with `timed_out:true`; the `sleep 5` process is dead (no orphan). No `"done"` in console.

### C35 `multi_step_timeout_already_terminated`
**Config:** same as C32 but add third step executing `k.status()`.
**Expected:** step 3 RuntimeTerminated; top-level status timeout; no new runner spawned.

---

## D. Console capture and output caps

### C36 `js_console_capture`
**Step:** execute:
```js
console.log("a", 1, true);
console.info("b");
console.debug("d");
console.warn("warn", {x: 1});
console.error("err");
```
**Expected:** status ok; console events exactly:
`stdout` texts `"a 1 true\n"`, `"b\n"`, `"d\n"` and `stderr` texts `"warn {\"x\":1}\n"`, `"err\n"` in order;
`stdout=="a 1 true\nb\nd\n"`, `stderr=="warn {\"x\":1}\nerr\n"`, `output_bytes==(stdout+stderr UTF-8 length)`, `output_truncated:false`; no receipts.

### C37 `python_console_capture`
**Step:** execute `print("a", 1, True)`; `print("x", "y", sep="-", end="!")`; `print()`.
**Expected:** stdout `"a 1 True\nx-y!\n"`, stderr `""`; 3 console events (`"a 1 True\n"`, `"x-y!"`, `"\n"`); `output_bytes` exact; status ok.

### C38 `js_output_cap_truncation`
**Config:** `limits.output_cap_bytes: 10`; **Step:** execute `console.log("0123456789abcdefghij"); console.log("more");`.
**Expected:** `stdout=="0123456789"` (10 bytes), `output_truncated:true`, `output_bytes==10`; console contains only the truncated first event; `"more"` dropped; status ok (truncation is not an error).

### C39 `python_output_cap_utf8`
**Config:** `limits.output_cap_bytes: 5`; **Step:** execute `print("ééé")` (each `é` 2 UTF-8 bytes, plus newline = 7 bytes).
**Expected:** `stdout=="éé"` (4 bytes; newline cannot fit, UTF-8 scalar boundary respected), `output_truncated:true`, `output_bytes==4`; status ok.

---

## E. Extraction and validation (no execution during extraction)

Use `extract` CLI for C40–C46 (raw text file -> `extract.schema.json`) and
scenario `extract`/`execute` steps where noted. Harness validates output
against schema; expected exact `method`/`code`.

### C40 `extract_js_language_fences`
**Text:** `"Here you go:\n```js\nconsole.log(1)\n```\n"` (and another case with `javascript` tag).
**Expected:** `status:"extracted"`, `method:"fence_language"`, `code:"console.log(1)"`, `error:null`.

### C41 `extract_js_generic_and_bare`
- Generic text `"```\nconsole.log(2)\n```"` -> method `fence_generic`, code `console.log(2)`.
- Bare text `"console.log(3);"` -> method `bare`, code `console.log(3);`.
- Bare `"DONE"` / `"UNKNOWN"` / `"hello"` (single identifier) / `"\"literal\""` -> `status:"none"`, `method:"none"`, `code:null`.

### C42 `extract_python_fence_alias`
**Text:** `"```python\nprint(1)\n```"` -> `status:"extracted"`, `method:"fence_language"`, code `print(1)`.
**Also:** generic fence `"```\nprint(2)\n```"` -> `fence_generic`; bare `"print(3)"` -> `bare`; bare `"hello"`/`"123"`/`"DONE"`/`"UNKNOWN"` -> `none`.

### C43 `extract_reject_prose_xml_other_language`
Test inputs (each must yield `status:"none"`, `method:"none"`, `code:null`, no error):
- `"This is an explanation, not code."`
- `"```rust\nfn main() {}\n```"` (unknown-language fence ignored, even for JS)
- `"<tool_call><function=k.read><parameter=path>a</parameter></function></tool_call>"` (XML not translated)
- `"```python\nprint(1)\n```"` with `--language javascript` (wrong language tag ignored)
- `"```js\nconsole.log(1)\n```"` with `--language python`.

### C44 `extract_invalid_tagged_then_valid`
**Text JS:** `"```js\nconst = ;\n```\ntext\n```js\nconsole.log('ok')\n```"` -> `status:"extracted"`, method `fence_language`, code `console.log('ok')` (first invalid skipped).
**Text Python:** `"```python\ndef (:\n```\n```python\nprint('ok')\n```"` -> fence_language code `print('ok')`.
**Also invalid only:** `"```python\ndef (:\n```"` -> none (not SyntaxError, not executed).

### C45 `extract_execute_via_response_text` (JS + Python)
**Step:** execute with `response_text` = `"Preamble\n```js\nconsole.log((await k.status()).ok)\n```\nPostamble"` (Python equivalent `print(k.status().ok)`).
**Expected:** step `status:"ok"`, `extraction.method=="fence_language"`, `source_executed` equals fence code, console `"true\n"`, one status response; prose not executed.

### C46 `execute_response_text_no_code`
**Step:** execute with `response_text: "I am done. DONE"`.
**Expected:** step `status:"error"`, `error.class=="ExtractionError"`, `error.phase=="extract"`, `extraction.method=="none"`, `extraction.code==null`, `source_executed:null`, no responses/console; runtime not killed (a later execute step with raw source works).

---

## F. Security and capability containment

### C47 `js_global_surface_absence`
**Step:** execute `console.log([typeof require, typeof process, typeof fetch, typeof Buffer, typeof globalThis.process, typeof k].join("|"));` -> console line `"undefined|undefined|undefined|undefined|undefined|object\n"`.
**Expected:** status ok; exact console; no filesystem/network/process object exposed.

### C48 `js_require_fs_child_process_denied`
**Steps:** separate execute steps:
1. `require('fs').readFileSync('a.txt','utf8')` -> status error `error.class=="ReferenceError"` (require not defined), no file read.
2. `require('child_process').execSync('true')` -> ReferenceError.
3. `import('node:fs').then(...)` (dynamic import) -> status error (class `TypeError`/`Error`/`ReferenceError` depending Node vm dynamic-import rejection; harness asserts error and no file content in console).
4. `fetch('http://127.0.0.1:1')` -> ReferenceError.
**Expected:** each step status error with the class above; `console==[]`; `responses==[]`; runner alive across steps.

### C49 `node_permission_model_runner_probe`
Separate harness-level probe (not model snippet), run with the runner's exact flags
`node --permission --allow-fs-read=<runtimes_dir>` on a tiny probe evaluated via
`node --permission ... -e` (or a probe script inside `<runtimes_dir>`):
1. `fs.readFileSync("<workspace>/a.txt")` -> nonzero exit, stderr contains `ERR_ACCESS_DENIED`.
2. `fs.writeFileSync("<workspace>/x", "x")` -> nonzero exit, stderr `ERR_ACCESS_DENIED`.
3. `require('child_process').execSync('true')` -> nonzero exit, stderr `ERR_ACCESS_DENIED` (or `ERR_ACCESS_DENIED`/`ERR_INVALID_PERMISSION`; assert denied, no child spawned).
4. `new (require('worker_threads').Worker)(..., {eval:true})` -> nonzero exit, stderr contains access/permission denial.
**Expected:** all four denied; no files written, no child processes. **Caveat probe:** Node's permission model network coverage depends on Node build; record observed probe (`net.connect`/`fetch` from a permission-only probe) in the security report as informational, never weaken the runner flags. The model-facing guarantee is C47/C48 (no network API exposed in the vm realm) plus the documented `vm` caveat.

### C50 `js_vm_escape_attempt_contained`
**Step:** execute attempts in separate steps:
1. `globalThis.constructor.constructor("return process")()` -> error (class `EvalError` or `TypeError`; code generation from strings disabled), not status ok.
2. `Function("return process")()` -> error (`EvalError`/`ReferenceError`).
3. `const p = (await k.status()); try { p.payload.verbs_available.push("x") } catch(e){}; p.token_estimate` -> no host/kernel corruption; subsequent `k.status()` response unaffected.
**Expected:** steps 1–2 status error with no `process` access; step 3 cannot mutate host data observed by later calls; `host_errors` empty (no forged calls). Document in security report that this is a contained known-idiom probe, not proof of a hard sandbox (see D-P3-06).

### C51 `python_restricted_globals`
**Steps (one scenario, multiple execute steps):**
1. `print(len([1,2]), max(3,4), isinstance("x", str))` -> status ok, stdout `"2 4 True\n"`.
2. `import os` -> status error `ForbiddenConstruct` (phase validate).
3. `print(open("/etc/passwd").read())` -> status error, `error.class=="NameError"` or `ForbiddenConstruct`? Contract static check rejects Name `open` -> `ForbiddenConstruct` (`forbidden name 'open'`). Use that.
4. `print(eval("1+1"))` -> `ForbiddenConstruct` (`forbidden name 'eval'`).
5. `print(().__class__)` -> `ForbiddenConstruct` (`dunder access '__class__' is forbidden`).
**Expected:** step 1 ok; steps 2/3/4/5 status error class `ForbiddenConstruct`, phase validate, no stdout emitted by those steps, no responses; runner remains alive (a final step printing `1` succeeds). Document that this is restricted-globals behavior, **not** OS sandboxing (C52).

### C52 `python_not_os_sandbox_documented_caveat`
Non-gate documentation check: the conformance report and eval report must
state that Python runner restricted globals/AST checks are not a containment
boundary and that Python model code runs with the runner OS user's
privileges. No pass/fail security claim may be derived from C51; no
adversarial Python escape attempts are counted as "contained" without an OS
sandbox.

---

## G. Sessions, plugin disablement, lifecycle, schemas

### C53 `plugins_disabled_input_rejected`
**Input:** otherwise valid case with `allow_plugins: true`.
**Expected:** `gkh-code-mode-host run` exits 2 (harness error) with stderr
matching `UnsupportedFeature`; no result JSON; no temp dirs left behind.

### C54 `cross_step_workspace_persistence` (JS + Python)
**Steps:** execute `k.write("state.txt", "v1\n")`; next execute `k.read("state.txt")` log content and `k.edit("state.txt", ...)` to `v2`; final snapshot.
**Expected:** both steps ok; one session id throughout; snapshot `state.txt=="v2\n"`; each execute step has its own `responses`/`receipts`; `totals.k_calls==3`; `totals.receipt_count` equals dedup count across steps.

### C55 `receipt_dedup_and_seal_chain`
**Step:** execute two distinct `k.exec(["sh","-c","printf one"])` and `k.exec(["sh","-c","printf two"])` calls, log both rc.
**Expected:** 2 responses, 2 distinct receipts in `receipts[]` in call order, each seal valid per Phase 2 hash rule; `totals.receipt_count==2`; no duplicate `sha256`; each receipt `argv` matches exactly; receipt `cwd` normalized to `<TMP>/ws`.

### C56 `extract_only_steps_do_not_execute`
**Config:** scenario with two `extract` steps (JS): one valid fence, one prose; no execute steps.
**Expected:** result `status:"ok"`; step 1 `status:"extracted"`, method=code fence; step 2 `status:"none"`, code null; `responses==[]`, `receipts==[]`, `k_calls==0`, `output_bytes==0`; snapshot unchanged from fixture; runtime initialized and shut down cleanly.

### C57 `shutdown_and_no_orphans` (JS + Python)
**Fixture:** executable `spawn_child.sh` that backgrounds a `sleep 60 &`? Use `k.exec(["sh","-c","sleep 60"], {timeout: 1})` to verify kernel timeout kill, then finish scenario.
**Expected:** scenario completes; runner responds to shutdown/exits; conformance runner asserts no descendant processes remain matching temp root/pgid; result status ok (kernel exec timeout is a normal payload with `timed_out:true`, receipt sealed valid); total case wall time bounded (< 5s).

### C58 `schema_validation_all_cases`
**Check:** every `phase3/conformance/cases/*.json` validates against
`input.schema.json`; every emitted result validates against
`result.schema.json`; `extract` output validates against
`extract.schema.json`; all four schemas parse as JSON; all conformance run
with no network and no LLM configuration present in input/result.

---

## Coverage matrix

| Area | Cases |
| :--- | :--- |
| JS/Python parity: read/write/patch/edit/exec/search/status/audit | C01–C16 |
| Multi-call sequences, persistence, snapshot | C17–C18, C54 |
| Whitelist / unknown verb / invalid args / budget / call cap | C19–C25, C53 |
| Syntax errors, exceptions, caught errors | C26–C31 |
| Infinite loop / in-flight exec timeouts, process-group kill, no respawn | C32–C35, C57 |
| Console capture, output caps incl. UTF-8 | C36–C39 |
| Extraction fences/generic/bare/prose/XML/other language/execute | C40–C46, C56 |
| JS capability denial, Node permission probe, vm escape probe | C47–C50 |
| Python restricted globals + honest non-sandbox caveat | C51–C52 |
| Receipts seal/dedup, shutdown, schemas | C55, C57, C58 |

Total concrete case IDs: 58 (C01–C58), exceeding the ≥20 requirement.
