# GKH Phase 3 Code-Mode Contract

**Status:** Normative for Phase 3 prototype implementation and deterministic
conformance. LLM-dependent paired evaluation is **deferred** (no endpoint).

**Protocol IDs:** input/result `gkh-codemode/1.0`; host↔runner NDJSON
`gkh-code-mode-rpc/1.0`.

**Reference implementation / oracle:** `phase2/core-rs` (Rust `gkh-core-rs`,
the host engine) and `grounded-kernel/src/grounded_kernel/` (semantic
reference for extraction and verb behavior). Do not modify
`grounded-kernel/` tracked files.

Schemas: `phase3/schemas/input.schema.json`,
`phase3/schemas/result.schema.json`, `phase3/schemas/rpc.schema.json`,
`phase3/schemas/extract.schema.json`.

---

## 1. Architecture and scope

```
model text ──extract/validate──► source
                                   │
                         gkh-code-mode-host (Rust, phase3/host-rs)
                         ├── owns Phase 2 Kernel session (workspace, env)
                         ├── owns receipts/provenance/budgets/whitelist
                         ├── launches one runner subprocess per scenario
                         └── NDJSON JSON-RPC over stdin/stdout (one pipe each)
                                   │
                    ┌──────────────┴──────────────┐
            js_runner.js (Node 26)      python_runner.py (venv Python 3.15)
            vm context, async k.*        restricted globals, sync k.*
```

Decisions:

1. **Node-driven JS code mode is the primary experiment.** The runner runs
   under Node's permission model plus a `vm` context, with no direct
   filesystem/network/process capability exposed. `k.*` is a host-brokered
   RPC proxy only.
2. **Python is a separate-process condition using the same host and wire
   protocol**, not the oracle driver. This isolates the language variable:
   same Rust kernel, same verb semantics, same budgets/timeouts/receipts,
   same extraction rules, same input/result schema. The oracle driver stays
   the semantic reference only.
3. **No LLM loop in Phase 3 host.** Extraction, execution, `DONE`/`UNKNOWN`
   turn loop, retries, and honesty gates belong to the deferred eval harness
   (see `phase3/eval/EVAL_PLAN.md`). The host returns raw results only.
4. **Core verbs only.** Prototype whitelist is `read`, `write`, `patch`,
   `edit`, `exec`, `search`, `status`, `audit_deliverables` (all core Phase 2
   verbs that fit the code-mode slice). `allow_plugins` is schema-reserved
   as `false`; `true` is rejected as `UnsupportedFeature`. Plugin verbs,
   `git_status` and the remaining ~57 kernel verbs are out of scope.
5. **Explicit observation in both languages.** Both runners require explicit
   `console.log` (JS) / `print` (Python). The oracle driver's auto-observe of
   a final bare expression is intentionally not adopted (accepted deviation
   D-P3-01) so the conditions do not differ in hidden capture behavior.
6. **No auto-respawn.** A wall timeout or runtime crash kills/terminates the
   runner for the rest of the scenario; later execute steps return
   `RuntimeTerminated`. This keeps timeout/security semantics honest and
   simple.

Out of scope: TypeScript type-checking/transpilation (JS snippets are plain
JavaScript; the language enum says `javascript`), Node/ECMAScript modules
(no `require`/`import` in snippets), driver harness, sealed held-out eval,
WASM/QuickJS hardening, Windows.

---

## 2. Security model (honest)

### 2.1 Node/JS condition

Launch contract (`phase3/runtimes/js_runner.js`):

```
node --permission --allow-fs-read=<runtimes_dir> <runtimes_dir>/js_runner.js
```

- `--permission` is mandatory. Host **refuses to run** a JS runner whose
  `initialize` reports `permission_model: false` (harness error, exit 2).
- Allowed permission flags: only `--allow-fs-read` for the runner's own
  directory (needed to load the runner script). **Never** pass
  `--allow-fs-write`, `--allow-child-process`, `--allow-worker`,
  `--allow-wasi`, `--allow-addons`, or any broader fs read path (never the
  workspace, `$HOME`, or `.`).
- Runner env is minimal and secret-free: `PATH=/usr/bin:/bin`,
  `LC_ALL=C`, `LANG=C`, `TZ=UTC`, `HOME=<TMP>/runner-home`,
  `TMPDIR=<TMP>/runner-tmp`; no `NODE_OPTIONS`, `NODE_PATH`, `PYTHONPATH`;
  `session.env` is **never** passed to the runner.
- Model code executes in a fresh `vm` context created with
  `vm.createContext(sandbox, {codeGeneration: {strings: false, wasm: false}})`
  inside a strict-mode async wrapper (see §8.1). Injected globals: `k`,
  `console`, and standard ECMAScript built-ins of the context realm. Not
  injected: `require`, `import`, `process`, `Buffer`, `fetch`, `WebSocket`,
  timers, `global` alias to host, host objects/functions.
- The `k` bridge is bootstrapped so that the host callback is captured in a
  context-realm closure and never exposed as a property; host objects/errors
  are never returned into the context (response/error values are recreated in
  the context realm). Dynamic import has no callback (`importModuleDynamically`
  unset) and `eval`/`new Function`/WASM are blocked by `codeGeneration`.
- Runner protocol uses fd 0/1 only; model console output is captured and sent
  as `k.console` notifications, never written raw to fd 1.

**Honest caveats (must be repeated in evals/security report):**

- `node:vm` is **not a security boundary** (Node documentation states this).
  The permission model is the process capability backstop for filesystem,
  child processes, workers, native addons and WASI. Node's permission model
  may not restrict all network APIs on every build; the runner exposes no
  network API and no module loader, but a determined `vm` escape could reach
  capabilities the Node process itself retains. Do not run untrusted
  adversarial code and treat the JS runtime as a hard sandbox.
- This prototype is defense-in-depth for model-authored eval code: no direct
  fs/net/process API in the language surface, permission-model denial at the
  process level for fs/child-process/worker, and all workspace effects routed
  through host-brokered kernel verbs with receipts and budgets.
- Future hardening (not Phase 3): WASM/QuickJS interpreter with no host
  bindings beyond an explicit RPC ABI, OS-level sandbox (seatbelt/landlock/
  namespaces), seccomp, or container isolation.

### 2.2 Python condition

- Launched as `<python> -I -B <runtimes_dir>/python_runner.py` with the same
  minimal clean env (`-I` isolates from `PYTHONPATH`/user site/env
  variables; `-B` avoids bytecode writes).
- Model code runs with restricted `__builtins__` (whitelist in §8.2) and a
  static AST pre-check rejecting dunder attribute/name access and dangerous
  names (`os`, `subprocess`, `socket`, `open`, `eval`, `exec`, `getattr`,
  `setattr`, `delattr`, `__import__`, `compile`, `globals`, `locals`, `vars`,
  `breakpoint`, `input`, `help`, `exit`, `quit`, ...). `k.*` is synchronous
  over the same RPC.
- **The Python runner is NOT OS-sandboxed.** Restricted globals/AST checks
  are a deterrent for accidental misuse, not a containment boundary; a
  motivated model could attempt interpreter introspection escapes and would
  have the runner process's OS user privileges (read/write files outside the
  workspace, spawn processes). Host brokering only protects kernel effects;
  direct escapes bypass the kernel. Therefore Python code mode in Phase 3 is
  for trusted deterministic conformance and model evals where the model is
  not an adversarial attacker, and this caveat must be included in any eval
  report. Future hardening: same OS-level sandbox as JS future work.

### 2.3 Host-side containment (both languages)

- All workspace changes by model code go through `k.call` → kernel verbs.
  The host enforces verb whitelist, argument validation, per-call token
  budget ceiling, `max_k_calls`, source size, frame size, output cap, wall
  timeout, and process-group kill.
- Kernel receipts/provenance are created by the Rust host and included in the
  result from host-owned copies; runner-supplied objects cannot add/forge
  receipts or responses.
- `k.exec` runs real subprocesses in the workspace via the Phase 2 kernel
  with isolated env and receipt capture; `cmd` can be a string or argv array.
  It is a brokered, receipted capability (default timeout 30s, host-capped to
  the remaining wall budget).

---

## 3. Wire protocol (`gkh-code-mode-rpc/1.0`)

UTF-8 **NDJSON** on runner stdin (host→runner) and runner stdout
(runner→host): exactly one JSON object per line, compact, no embedded raw
newlines (`JSON.stringify`/`json.dumps` escaping). JSON-RPC 2.0 subset:
`jsonrpc:"2.0"`, request `{id,method,params}`, response `{id,result}` or
`{id,error:{code,message,data?}}`, notification `{method,params}` without
`id`. Full shapes: `phase3/schemas/rpc.schema.json`.

### 3.1 Methods

| Direction | Method | Params | Result |
| :--- | :--- | :--- | :--- |
| host→runner | `initialize` | `{protocol_version, language, limits:{wall_timeout_ms,max_source_bytes,max_frame_bytes,output_cap_bytes}}` | `{protocol_version, language, runtime_version, permission_model, capabilities:["k.call","k.console"]}` |
| host→runner | `execute` | `{execute_id, source, wall_timeout_ms, max_k_calls}` | `{status:"ok"|"error", error:null|{class,message}}` |
| runner→host | `k.call` | `{execute_id, call_id, verb, args}` (call_id starts at 1 per execute, monotonic) | `{response:<Phase 2 Response object>}` |
| runner→host | `k.console` (notification) | `{execute_id, stream:"stdout"|"stderr", text}` | none |
| host→runner | `shutdown` | `{}` | `{}` then runner exits 0 |
| host→runner | `ping` (optional) | `{}` | `{}` |
| host→runner | `cancel` (notification, reserved) | `{execute_id}` | none; Phase 3 host does not rely on it |

Host→runner IDs and runner→host IDs are independently monotonic starting at
1. Requests are answered in order per direction; only one `execute` is in
flight at a time and no other host→runner request is sent while it runs.
`k.call` requests are serialized (one in flight) by the runner.

### 3.2 Lifecycle

1. Host spawns runner with `process_group(0)` / new session, stdout/stderr
   pipes, stdin pipe; drains stderr in a thread (keeps last 4096 bytes for
   diagnostics; never part of protocol).
2. Host sends `initialize`, waits up to 5000ms. Failure/missing/invalid
   result or (for JS) `permission_model:false` is a **harness error, exit 2**
   (no result JSON). `runtime_version`: JS `process.version`; Python
   `sys.version.split()[0]`.
3. For each execute step: validate size, extract if needed, send `execute`,
   serve `k.call`/`k.console` until the `execute` response arrives or the
   wall deadline fires.
4. After all steps, if runner is alive send `shutdown`, wait up to 500ms for
   the response/exit, then `SIGKILL` the process group if still alive. Host
   always reaps; no orphan processes.

### 3.3 Framing, purity, cancellation, timeout

- **Stdout purity:** runner fd 1 carries only protocol lines. Any stray
  non-JSON line or malformed/oversized frame from runner is `ProtocolError`
  (host kills the process group, step status `error`, `killed:true`).
  Frames exceeding `limits.max_frame_bytes` (including newline) are rejected
  as `ProtocolError`. Runner must also reject oversized host frames.
- **Cancellation:** authoritative cancellation is host `SIGKILL` to the
  runner process group at the wall deadline (and on forced shutdown). The
  runner's own timer may reject pending work earlier but the host treats
  only the deadline as `timeout`. `cancel` notification is reserved/no-op.
- **Timeout semantics:** host deadline is per execute step, measured from
  sending `execute` to its result/kill. Pure infinite loops are killed
  within `wall_timeout_ms + 250ms`. In-flight kernel calls are synchronous on
  the host; `k.exec`'s kernel timeout is clamped to
  `max(1, ceil(remaining_wall_ms/1000))` seconds, so worst-case timeout
  completion is `wall_timeout_ms + 1000ms + kill slack`; conformance allows
  `< wall_timeout_ms + 1500ms`. A kernel response that completes after the
  deadline is still recorded in `responses`/`receipts` before kill.
- **Shutdown / runner crash:** EOF/exit before an execute response (and not a
  host kill) is `RuntimeCrashed`; subsequent execute steps return
  `RuntimeTerminated` without launching a new runtime.

### 3.4 Host `k.call` handling and errors

On `k.call`, host validates `execute_id` matches active step, increments call
count, checks whitelist, validates `verb` exists, validates argument names/
types, validates/clamps budget, then dispatches to the Phase 2 `Kernel`.
Successful calls produce a Phase 2 `Response` recorded in `responses`
(host-owned). Rejected calls produce a JSON-RPC error and a `host_errors`
entry; the kernel is not invoked and no response/receipt is added.

| `error.code` | `data.class` | Condition / message |
| :--- | :--- | :--- |
| -32001 | `PermissionDenied` | verb not in `allowed_verbs`: `verb '<verb>' is not in allowed_verbs` |
| -32002 | `UnknownVerb` | verb not a supported code-mode verb: `unknown verb '<verb>'` |
| -32003 | `InvalidArguments` | missing/unknown/wrong-type arg: `missing required argument '<name>'`, `unknown argument '<name>'`, `argument '<name>' must be <type>`; also non-integer or `<=0` budget |
| -32004 | `BudgetExceeded` | requested `budget > limits.per_call_budget`: `budget <n> exceeds per_call_budget <limit>` |
| -32005 | `MaxCallsExceeded` | call attempt exceeds step `max_k_calls`: `max_k_calls <limit> exceeded` |
| -32006 | `ProtocolError` | malformed frame/order/state: detail |
| -32007 | `HostError` | kernel returned `Err` (`KernelError`/`Type`/`Value`): exact Phase 2 error message; include `data.class` = `"KernelError"` |
| -32601/-32602/-32603/-32700 | `ProtocolError` | unknown method / invalid params / internal / parse error |

Runner maps `k.call` error responses to a rejected promise (JS) / raised
`KernelCallError` (Python, exposed in globals) with `.code` and `.class`
attributes and message `"<class>: <message>"`. If uncaught, execute returns
`status:"error"`, `error.class` = `"KernelCallError"` and the same message.
A caught error lets the model continue; it still appears in `host_errors`.

Host validation is strict: argument keys are named only (no positional);
unknown keys rejected; strings/numbers/booleans/arrays validated per verb
(§4.2). Budget resolution: if `budget` omitted use verb default, then clamp
to `per_call_budget`; if provided it must be a positive integer and
`<= per_call_budget` (else `BudgetExceeded`) — no silent clamp of explicit
over-ceiling requests.

### 3.5 Console capture

Runners emit one `k.console` notification per `print`/`console.*` call with
text already including its terminator. Host applies the step output cap
(`output_cap_bytes`, total UTF-8 bytes across both streams):

- Events are accepted in arrival order. If a new event would exceed the
  remaining cap, the host keeps the longest UTF-8 prefix of its text that fits
  (never splitting a scalar), appends it as a `console` event, sets
  `output_truncated:true`, and drops all later events. No marker is appended.
- `stdout`/`stderr` in the step result are the concatenation of accepted
  events for that stream; `output_bytes` = UTF-8 bytes of `stdout`+`stderr`.
- Console events received after timeout are discarded; events already
  accepted before kill are preserved.

Formatting rules:

- **JS:** `console.log/info/debug` → stdout; `console.warn/error` → stderr.
  Arguments joined by a single space; strings as-is; primitives via `String`;
  `Error` → `${name}: ${message}`; objects/arrays compact `JSON.stringify`
  (function/BigInt-safe fallback `String`); then `"\n"`. Other console
  methods are undefined (TypeError if called).
- **Python:** custom `print(*args, sep=' ', end='\n')` → stdout only; each arg
  formatted with `str`; keyword args other than `sep`/`end` raise `TypeError`.
  No stderr sink is exposed in Python.

---

## 4. Model-facing `k` API

Both conditions expose the same verb names and response fields; only the
call convention is language-natural (accepted difference, documented in
prompts): **JS methods return Promises and must be `await`ed; Python methods
are synchronous and blocking.**

### 4.1 Response view

`k.call(verb, args)` and convenience methods resolve/return a plain object:

```json
{
  "ok": true,
  "verb": "read",
  "payload": { "...": "Phase 2 payload" },
  "receipts": [ "same array as provenance.commands" ],
  "token_estimate": 123,
  "estimate_method": "len(json.dumps(payload)) // 4 — heuristic chars-to-tokens estimate",
  "budget": 1200,
  "truncated": false,
  "provenance": {"commands": ["..."], "timestamp": "...", "dbs": {"atheneum": "..."}, "git_head": null}
}
```

`ok = not bool(payload.error)` (Phase 2 `Response.ok()`). `receipts` is an
alias of `provenance.commands` added for model ergonomics; the canonical
result `responses[]` are the Phase 2 response objects without `ok`/`receipts`
(§6.2).

### 4.2 Verb arguments and defaults

Named fields only. Host validates and calls the matching Phase 2 `Kernel`
method; payloads/receipts/truncation/errors are exactly Phase 2 semantics.

| verb | required | optional (default) | Phase 2 kernel call |
| :--- | :--- | :--- | :--- |
| `read` | `path` string | `start`,`end`,`start_line`,`end_line` int\|null; `budget` int (1200) | `read(path,start,end,start_line,end_line,budget)` |
| `write` | `path` string, `content` string | `overwrite` bool (true); `budget` int (400) | `write(path,content,overwrite,budget)` |
| `patch` | `path`, `target`, `replacement` strings | `budget` int (400) | `patch(path,target,replacement,budget)` |
| `edit` | `path` string | `search`,`replace`,`target`,`replacement` strings (""); `budget` int (400) | `edit(path,search,replace,target,replacement,budget)` |
| `exec` | `cmd` string or array of strings | `timeout` int 1..600 (30); `budget` int (400) | `exec(cmd,timeout,budget)` (host clamps timeout to remaining wall budget as in §3.3) |
| `search` | `pattern` string | `path` string ("."); `include_tests` bool (false); `context_lines` int >=0 (0); `budget` int (1000) | `search(pattern,path,include_tests,context_lines,budget)` |
| `status` | — | `budget` int (1200) | `status(budget)` |
| `audit_deliverables` | `path` string | `claims` array\|null; `scan_scope` string ("diff"); `budget` int (1200) | `audit_deliverables(path,claims,budget,scan_scope)` |

Convenience forms (both languages; aliases identical):

- JS: `await k.read(path, opts?)`, `await k.write(path, content, opts?)`,
  `await k.patch(path, target, replacement, opts?)`,
  `await k.edit(path, opts?)`, `await k.exec(cmd, opts?)`,
  `await k.search(pattern, opts?)`, `await k.status(opts?)`,
  `await k.audit_deliverables(path, opts?)`, where `opts` is a plain object
  whose keys merge into `args` (e.g. `k.read("a.py", {start_line: 1,
  end_line: 20})`). Unknown opts keys are forwarded and rejected by host.
- Python: `k.read(path, **opts)`, `k.write(path, content, **opts)`,
  `k.patch(path, target, replacement, **opts)`, `k.edit(path, **opts)`,
  `k.exec(cmd, **opts)`, `k.search(pattern, **opts)`, `k.status(**opts)`,
  `k.audit_deliverables(path, **opts)`.
- Generic: JS `await k.call(verb, args)`; Python `k.call(verb, args)`.

Missing required positional arguments may raise a runner-language
`TypeError` before calling host (JS) or Python `TypeError` (host
`InvalidArguments` for missing keys inside `args`/opts).

Note: `k.status()` uses a host default budget of 1200 (not Phase 2's 400
call-site default) so its payload still lists all 65 Phase 2 `verbs_available`
and the plugin listing even when `allowed_verbs` is a subset. The response is
still the exact Phase 2 `status(1200)` payload. Host whitelist is
authoritative; this deliberate code-mode default is D-P3-02.

---

## 5. Extraction and validation contract

Extraction is deterministic, pure, and **never executes code**. Validation
is compile-only: JS compiles the wrapped source with `new vm.Script(...)`
(no `runInContext`); Python uses `compile(source, "<model>", "exec")` or
`ast.parse` in extraction. Node `vm.Script` compile and Python `compile` are
the only syntax checks.

Input is a model `response_text` string. Host does not strip
`<think>` wrappers; callers/eval harness must pass post-cleaned content
consistent with the oracle driver's `_strip_think`. XML tool-call markup is
out of scope and never translated.

Algorithm:

1. **Harness-rule intervention prefix:** if `"[HARNESS RULE"` occurs in text,
   run steps 2–5 on the suffix starting at the last occurrence. If that
   yields code, return it (method/error from suffix). Otherwise run steps 2–5
   on the full text.
2. **Language-tagged fences:** scan Markdown fence lines (`optional spaces +
   ``` + info string`). A fence's language tag is the first whitespace-
   delimited token of the info string, lowercased. For `javascript`, tags
   `javascript` and `js` match; for `python`, tag `python` matches. In
   document order, take each matching block from the line after the opening
   fence up to its closing fence line (`optional spaces + only backticks +
   optional spaces`) or end of text if unclosed. Trim the block; if it
   compiles, return it with method `fence_language`. Invalid tagged blocks are
   skipped (continue to next matching block; never fall back to treating that
   block as generic).
3. **Generic fences:** in document order, take fences whose info string is
   empty/whitespace only (fences tagged with any other language are ignored
   completely). Trim block; first block that compiles returns with method
   `fence_generic`.
4. (XML tool calls: not handled; skip directly to step 5.)
5. **Bare fallback:** let `s = text.strip()`. If empty, or begins with
   `DONE` or `UNKNOWN` as a word (`/^(?:DONE|UNKNOWN)\b/`), return no code.
   If `s` contains a fence marker (```), do not use bare fallback. Otherwise
   validate without executing:
   - **Python:** `ast.parse(s)`; reject if parse fails or if every top-level
     statement is an `Expr` whose value is `ast.Name` or `ast.Constant`
     (matches oracle non-trivial statement check; reject empty body).
   - **JavaScript:** compile wrapped source (below); reject if it fails, or
     if `s` is a single identifier / member chain
     (`/^[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*$/`), or a single string /
     number / boolean / null / undefined literal.
   If accepted, return `s` with method `bare`. Prose is thus never executed:
   ordinary prose fails compile; a single word fails the bare-token rejection.
   If rejected, return no code (method `none`).
6. If nothing matches: extraction result has `method:"none"`, `code:null`.
   No error object for a plain "no code found" extract step; an execute step
   using `response_text` with no code fails with `ExtractionError`.

JS wrapper used for syntax validation, bare validation and execution:

```js
(async () => {
"use strict";
<source>
})()
```

Compiled with `new vm.Script(wrapped, {filename: "<model>"})`; top-level
`await` works; `return` at top level returns from the async IIFE (value
ignored). Static `import`/`export` is a syntax error (no modules).

---

## 6. Scenario input and result semantics

Schemas: `input.schema.json`, `result.schema.json`.

### 6.1 Input

Top-level fields: `schema_version:"gkh-codemode-input/1.0"`, `id`,
optional `description`, `language` (`javascript`|`python`), `workspace`
fixture (`name`, `files`, `executables`, `dirs`, optional `git`), `session`
(`session_id`, optional `atheneum_db_rel`, optional `env` extra kernel env),
optional `allowed_verbs` (default all 8), `allow_plugins` (must be false),
`limits`, and `steps` (1..16).

Limits (defaults/max): `per_call_budget` 1200/2000, `wall_timeout_ms`
10000/120000, `output_cap_bytes` 16384/262144, `max_k_calls` 32/256,
`max_source_bytes` 65536/262144, `max_frame_bytes` 1048576/4194304. Step
execute fields (`budget`, `wall_timeout_ms`, `output_cap_bytes`,
`max_k_calls`) may only lower limits; exceeding a limit is invalid input
(harness error exit 2). Validation is strict (`additionalProperties:false`).

Steps: `kind:"extract"` with `response_text`; `kind:"execute"` with either
raw `source` or `response_text` (extracted first). One session and one
runtime per scenario; steps run in order; workspace mutations persist across
steps.

Host fixture/workspace: creates a fresh temp root per scenario with
`<TMP>/<name>` workspace, `<TMP>/home`, `<TMP>/tmp`, `<TMP>/bin` (if
executables), applies files (0644), executables (0755), dirs, optional git
init/commit (Phase 2 scenario env semantics: fixed author/committer dates
`2026-01-01T00:00:00+00:00`, isolated config), cleans up on exit (debug
`--keep-temp` optional). Kernel env = Phase 2 `build_session_env` (isolated
HOME/TMPDIR/PATH, `LC_ALL/LANG=C`, `TZ=UTC`, `GKH_SESSION_ID`,
`PYTHONDONTWRITEBYTECODE=1`, `PYTHONHASHSEED=0`, git ceiling/config) merged
with `session.env` overrides. Never touches real `$HOME` or network.

### 6.2 Result

Raw result fields: `schema_version:"gkh-codemode-result/1.0"`,
`scenario_id`, `language`, `runtime` (`kind`, `version`,
`permission_model`, `flags`), `session` (`workspace_name`, `session_id`),
`steps[]`, `status`, `totals`, `snapshot`.

Execute step result fields: `kind:"execute"`, `status`
(`ok`|`error`|`timeout`), `error` (`null` or `{class,message,phase}`),
`extraction` (`null` unless `response_text` was provided, else
`{method,code,error?}`), `source_executed` (source string sent to runtime,
`null` if runtime never received it), `timed_out`, `killed` (host killed the
runner process group), `duration_ms`, `console[]` (`{stream,text}`), `stdout`,
`stderr`, `output_bytes`, `output_truncated`, `call_count` (responses +
host_errors), `responses[]` (Phase 2 Response objects), `receipts[]`
(sealed audit copies of this step's response receipts, deduplicated by sealed
`sha256` and kept in first-occurrence order; in-process
`read`/`write`/`patch`/`edit` response receipts are unsealed in Phase 2, so the
host seals the result copies with the Phase 2 seal rule while leaving
`responses[]` unchanged), `host_errors[]` (`{call_id,verb,class,message}`),
`observation_token_estimate` (sum of `token_estimate` over responses).

Extract step result: `kind:"extract"`, `status`
(`extracted`|`none`|`error`), `method`, `code`, `error` (null unless internal
failure). Extraction `none` is informational, not a top-level error.

Top-level `status`: `timeout` if any execute step timed out; else `error` if
any execute step has status `error`; else `ok`. `totals.duration_ms` = host
wall time for the scenario; `totals.k_calls` = sum `call_count`;
`totals.receipt_count` = dedup receipts across all steps;
`totals.observation_token_estimate` = sum; `totals.output_bytes` = sum.
`snapshot.workspace_files` = all regular files under workspace after all
steps, excluding anything under `.git/`, sorted by relative path, each
`{sha256, size, encoding:"utf8"|"base64", text}` (text full UTF-8 content or
null for base64).

Error classes and phases (`error.phase`):

| class | phase | condition |
| :--- | :--- | :--- |
| `ExtractionError` | extract | execute step `response_text` yielded no code |
| `SourceTooLarge` | validate | execute source UTF-8 bytes > `max_source_bytes` |
| `SyntaxError` | validate/execute | compile failure in runner/wrapper |
| `TimeoutError` | execute | wall deadline; `status:"timeout"`, `timed_out:true`, `killed:true` |
| `RuntimeCrashed` | execute | runner EOF/exit unexpectedly; `killed:false` |
| `RuntimeTerminated` | execute | step attempted after prior timeout/crash/protocol kill |
| `ProtocolError` | execute | malformed/oversized runner frame; host kills; `killed:true` |
| `KernelCallError` | execute | uncaught `k.call` rejection (message `"<class>: <msg>"`) |
| `ForbiddenConstruct` | validate | Python runner static AST rejection (import, dunder access, forbidden name) |
| engine exception name | execute | uncaught model exception in JS/Python (`ReferenceError`, `TypeError`, `NameError`, `ZeroDivisionError`, ...) |
| (else host `HostError` etc.) | host | only via k.call rejection paths |

Runner execute error `class` for uncaught model exceptions: JS `err.name`
if non-empty else `"Error"`; Python `type(exc).__name__` (including
`SystemExit`). Message: `err.message`/`String(err)` (JS), `str(exc)`
(Python), truncated to 4096 bytes. Result does not include stack traces.

`killed` is true only when host sent a kill signal to the runner group
(timeout, protocol violation, forced shutdown during a step). A process that
crashes itself has `killed:false`.

---

## 7. Rust host contract (`phase3/host-rs`)

Package/bin `gkh-code-mode-host` version `0.1.0`, edition 2021, lib optional.
Depends on `gkh-core-rs = { path = "../../phase2/core-rs" }` plus exact-pinned
deps already in the offline cache (`serde`, `serde_json` with
`preserve_order`, `sha2`, `hex`, `libc`); commit `Cargo.lock`; build
`--locked --offline`. No new network/storage crates, no `clap`, no LLM/HTTP
client.

CLI:

```
gkh-code-mode-host --version
  -> gkh-code-mode-host 0.1.0 (gkh-codemode/1.0)
gkh-code-mode-host run --input <path> [--output <path>]
  [--node <path>] [--python <path>] [--runtimes-dir <path>]
gkh-code-mode-host extract --language <javascript|python> --input <path> [--output <path>]
```

- `run` writes pretty JSON (2 spaces, insertion key order, trailing newline)
  to `--output` (or `-`/stdout). Exit 0 when the scenario completed (even if
  result status is `error`/`timeout`); exit 2 for CLI/IO/invalid JSON/schema/
  unsupported feature/missing runtime/initialize failure (stderr
  `gkh-code-mode-host: harness error: ...`).
- `extract` reads a raw UTF-8 response text file and writes JSON conforming
  to `phase3/schemas/extract.schema.json`; exit 0 even when method is `none`,
  exit 2 IO/CLI error.
- Runtime resolution: JS executable `--node` > `GKH_NODE` > `node` on PATH;
  Python `--python` > `GKH_PYTHON` > `<repo>/grounded-kernel/.venv/bin/python`
  (repo root = two levels above `CARGO_MANIFEST_DIR`; if absent, harness
  error). Runtimes dir: `--runtimes-dir` > `GKH_RUNTIMES_DIR` >
  `<CARGO_MANIFEST_DIR>/../runtimes` (absolute).
- Suggested modules: `main.rs`, `extract.rs`, `protocol.rs` (NDJSON framing/
  JSON-RPC), `runtime.rs` (spawn, process group, reader threads, deadline,
  kill/reap, stderr tail), `host.rs` (scenario validation, fixture setup,
  kernel session, verb validation/dispatch, console caps, result assembly),
  `result.rs` (schemas/serialization). Single-threaded kernel access on main
  loop; reader threads only move bytes.
- Kernel access: construct `gkh_core_rs::kernel::Kernel` with isolated cwd,
  atheneum path, session id, env; call the public verb methods (§4.2). Map
  `Err(KernelError/Type/Value)` to host error code -32007 with
  `data.class:"KernelError"` and original message. Do not reimplement kernel
  semantics; Phase 2 payload/receipt/provenance/truncation must pass through
  byte-for-byte. Host `Kernel::shutdown()` at end (no plugins were invoked).
- No model loop, no prompt assembly, no network, no LLM calls, no mutations
  outside the per-scenario temp root (and `--output`).

Validation gate: `cargo fmt --check`,
`cargo clippy --locked --offline --all-targets -- -D warnings`,
`cargo test --locked --offline`, debug+release build offline, and schema
validation of inputs/results.

---

## 8. Runtime contracts

### 8.1 `phase3/runtimes/js_runner.js`

- Node ≥ 22/26; invoked only with the flags in §2.1; JS `initialize` reports
  `permission_model:true` only when the permission model is actually active
  (e.g. `process.permission.has("fs.write") === false` with `--permission`);
  otherwise false. `runtime_version = process.version`.
- Reads stdin asynchronously (line framing), writes stdout synchronously via
  `fs.writeSync(1, line)` / `process.stdout.write` only for protocol frames
  (safe under permission model; writing to stdout is not fs-write
  permission). `k.console` notifications are sent via protocol.
- On `execute`: compile wrapped source in a fresh context per execute (or a
  persistent context with fresh globals; model namespace must not leak
  between execute steps except workspace/kernel state). Compile errors
  (`SyntaxError` expected) return `status:"error"` without running.
  `execute` result returned only after the async IIFE settles; uncaught
  rejection maps to error. `max_k_calls` enforced by host; runner forwards
  calls.
- `k` methods are async functions returning a response view object (§4.1).
  Pending k.call promises resolve when host response with matching id
  arrives. `console` capture happens in the context-realm wrapper and emits
  `k.console`.
- `shutdown` responds `{}` and exits 0 after flushing stdout. On stdin EOF
  exits 0 unless execute in flight.

### 8.2 `phase3/runtimes/python_runner.py`

- Launched with `-I -B` (see §2.2); stdlib only. Line-framed synchronous
  protocol loop reading stdin; writes stdout only protocol frames, flushed.
  Since `k.call` is synchronous, while waiting for the response line it
  ignores unrelated notifications (reserved `cancel`).
- Runs model code via `exec(code, ns, ns)` with `ns = {"__builtins__":
  whitelist, "k": proxy, "print": captured_print,
  "KernelCallError": KernelCallError}`. No `__name__`, `__file__`, `open`,
  `__import__`, `eval`, `exec`, `compile`, `globals`, `locals`, `vars`,
  `getattr`, `setattr`, `delattr`, `input`, `breakpoint`, `help`, `exit`,
  `quit`, `classmethod`, `staticmethod`, `property`, `type`, `object`,
  `super`, `dir`, `id`, `hasattr`, `__build_class__`. Whitelist: `len`,
  `range`, `str`, `int`, `float`, `bool`, `list`, `dict`, `set`, `tuple`,
  `max`, `min`, `sum`, `zip`, `enumerate`, `reversed`, `sorted`, `all`, `any`,
  `isinstance`, `Exception`, `ValueError`, `TypeError`, `RuntimeError`,
  `KeyError`, `IndexError`, `ZeroDivisionError`. (Class definitions are not
  supported; use functions/dicts.)
- Static AST pre-check before compile/exec: reject `ast.Import` /
  `ast.ImportFrom` (`import statements are forbidden`), `ast.Attribute` with
  `attr.startswith("__")` (`dunder access '<attr>' is forbidden`), and
  `ast.Name` with `id.startswith("__")` or in the forbidden list (`os`,
  `subprocess`, `socket`, `open`, `eval`, `exec`, `compile`, `getattr`,
  `setattr`, `delattr`, `__import__`, `globals`, `locals`, `vars`, `input`,
  `breakpoint`, `exit`, `quit`) (`forbidden name '<name>'`). Violations
  return error class `ForbiddenConstruct` (phase validate). This check runs
  in addition to compile and before exec; syntax errors still map to
  `SyntaxError`. This is a deterrent, not a sandbox (§2.2).
- `k` proxy has `call(verb, args)` and the convenience methods (§4.2); each
  sends `k.call` and blocks for response; error responses raise
  `KernelCallError`. Uncaught model exceptions map to class/type name and
  message. `shutdown` responds `{}` and exits 0.

---

## 9. Conformance and determinism

Conformance cases and expected outcomes: `phase3/conformance/CASES.md`.
Cases are authored as input JSON under `phase3/conformance/cases/` (to be
built by implementers) and run via
`python3 phase3/conformance/run_conformance.py` (to be built; stdlib only,
must run host with `--node`/`--python`/`--runtimes-dir`, validate result
against schema, validate every receipt seal/hash chain independently, apply
normalization, compare to expectations, verify no orphan child processes,
and fail on divergence).

Normalization (raw results contain real nondeterminism):

- Replace the scenario temp root (and equivalent workspace paths) with
  `<TMP>`; replace timestamps (`started_at`, `provenance.timestamp`) with
  `<TIMESTAMP>`; `duration_ms` with `<DURATION>` for comparisons, while
  maintaining separate timing assertions for timeout cases; normalize receipt
  `sha256`/`prev_sha256` only after independent seal validation; keep receipt
  structure (argv, cwd, returncode, stdout/stderr, timed_out, stdin) exact
  except `<TMP>` substitution. Keep payload key order/content exact (minus
  `<TMP>`/timestamps) so kernel parity drift is caught.
- Error messages: temp root substituted; assertions check class/phase and
  exact message where specified in CASES.md, otherwise prefix/substring.
- All conformance runs are offline, no LLM, no network, isolated temp dirs.

Accepted deviations / gaps (Phase 3):

- **D-P3-01:** no auto-observe of final expression; explicit
  `console.log`/`print` required (both languages).
- **D-P3-02:** `k.status()` payload remains Phase 2 kernel payload including
  all 65 `verbs_available` and plugins; allowed-verb filtering is host-side.
- **D-P3-03:** Python extraction accepts only `python` language fence (plus
  generic/bare), JS accepts `javascript`/`js`; unknown-language fences are
  ignored rather than executed as generic. XML tool calls are not extracted.
- **D-P3-04:** TypeScript syntax/transpilation not supported; JS condition is
  plain JavaScript.
- **D-P3-05:** plugins disabled (`allow_plugins:false`); no plugin verbs.
- **D-P3-06:** Python runner is not an OS sandbox; restricted globals are not
  a security boundary. JS `vm` is not a security boundary; Node permission
  model is capability defense-in-depth only.
- **D-P3-07:** runtime not respawned after timeout/crash in a scenario.
- **D-P3-08:** LLM-dependent paired eval not run (no endpoint); see
  `phase3/eval/EVAL_PLAN.md`.
- **D-P3-09:** Phase 2 kernel parity gaps apply transitively (remaining verbs,
  dynamic plugins, daemon, etc. from Phase 2 register).

---

## 10. G3 gate mapping (plan.md Phase 3)

| G3 requirement | Phase 3 artifact | Status |
| :--- | :--- | :--- |
| Sandboxed JS/TS runtime + host RPC proxy | §2.1, §3, §8.1, `js_runner.js` | prototype + documented caveats; not a hard sandbox |
| Shared code-mode protocol (extract/validate/timeout/observations/receipts) | §3–§6, schemas, Python control §8.2 | to implement/verify via conformance |
| Prompt parity | `EVAL_PLAN.md` (same task/prompt template, language examples only) | deferred with eval |
| Paired evals (2 model families, JS/TS subset) | `EVAL_PLAN.md` | **deferred — no endpoint**; no fabricated baseline |
| Negative probes + DONE/UNKNOWN gates | `EVAL_PLAN.md` + harness (deferred); extraction rejects terminal tokens | deferred |
| Authoring guidance + capability differences | `README.md`, `EVAL_PLAN.md`, D-P3 items | documented |
| Adopt only with meaningful repeatable advantage; else archive | preregistered decision rules in `EVAL_PLAN.md` | decision deferred; default remains Python |

Recommendation cannot be made until deterministic conformance is green and
paired model evals run under a configured endpoint.
