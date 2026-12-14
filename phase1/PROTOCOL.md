# GKH Adapter Protocol v1 (`gkh-adapter/1.0`)

**Status:** Normative for Phase 1. Implementers must build exactly against this
document; any divergence is a conformance failure unless recorded in the
"Intentional deviations" section.

**Scope:** One capability (`git_status`) implemented by three adapters
(Python sidecar, Node sidecar, Rust/WASM guest) under one host
(`gkh-adapter-host`, Rust, offline build, wasmtime 27.0.0).

Normative schemas live in `phase1/schemas/`. The WIT capability interface is in
`phase1/wit/adapter.wit`. Conformance cases are in
`phase1/conformance/CASES.md`.

---

## 0. Terms and canonical encodings

- **Host**: the Rust binary `gkh-adapter-host` (package `gkh-adapter-host` in
  `phase1/host-rs/`). It owns policy, receipts, budgets, timeouts, provenance.
- **Adapter**: a sidecar process or a WASM guest instance. It owns only
  capability logic and may touch the outside world *only* through host
  callbacks/imports.
- **Workspace**: the canonical absolute directory `policy.workspace`. All
  brokered process cwd values and all `git_status(path=...)` paths must
  canonicalize inside it.
- **Verb**: a named capability in a manifest (v1: only `git_status`).

### 0.1 Canonical JSON (used for hashing, sealing, estimates, CLI output)

`canonical_json(value)` is **Python-compatible ASCII JSON**:

- object keys sorted lexicographically by Unicode code point (UTF-8 byte order
  for valid UTF-8; Rust `BTreeMap<String, _>` order);
- no insignificant whitespace: separators are `,` and `:`;
- strings: escape `"` -> `\"`, `\` -> `\\`, control characters
  `< 0x20` using `\b \f \n \r \t` where applicable, otherwise `\u00xx`
  (lowercase hex); all non-ASCII code points escaped as `\uXXXX` lowercase,
  astral code points as a UTF-16 surrogate pair (`\ud83d\ude00`); `/` is not
  escaped;
- booleans/null as JSON literals; numbers in v1 are integers only (no floats in
  sealed/hashed/estimated structures; `bench` output is exempt from canonical
  output);
- encoded as UTF-8 bytes.

Equivalence: `json.dumps(value, sort_keys=True, separators=(",", ":"),
ensure_ascii=True).encode("utf-8")` in Python. This is the same encoding GKH
uses for `CommandReceipt.seal()`, so receipts stay oracle-compatible even for
non-ASCII paths/output.

`estimate(payload) = len(canonical_json(payload)) // 4` (integer floor).

---

## 1. Capability semantics: `git_status`

### 1.1 Input

```json
{"path": "."}
```

- `args` must be a JSON object. Only the key `path` is allowed
  (`additionalProperties: false`). Unknown keys -> `INVALID_ARGS`.
- `path` is optional, default `"."`; if present it must be a non-empty string
  that contains no NUL (`\u0000`) -> otherwise `INVALID_ARGS`.
- `path` may be relative (resolved against `policy.workspace`) or absolute.
  Resolution is performed by the **host** before the adapter is called:
  1. join relative paths onto the canonical workspace;
  2. filesystem-canonicalize the result (following symlinks, requiring
     existence). Not found -> `PATH_NOT_FOUND`. Other canonicalize failure ->
     `INVALID_ARGS`.
  3. if the canonical result is not equal to or a descendant (component-wise)
     of the canonical workspace -> `PATH_OUTSIDE_WORKSPACE`, plus a
     `permission_denied` event `{permission:"fs_read", target:<canonical or raw path>}`.
     Symlinks that escape the workspace therefore fail here.
  4. if the canonical result is not a directory -> `INVALID_ARGS`.
- The host passes the normalized args `{"path": "<canonical-absolute-path>"}`
  to the adapter (both sidecar `invoke.params.args` and WASM `gkh_call`
  request). Adapters MUST use the supplied path as the process cwd and MUST NOT
  perform their own workspace checks.
- `budget` is a host-level parameter (CLI `--budget`), not an args key.

### 1.2 Adapter action

The adapter requests exactly one host-brokered command:

```
argv = ["git", "status", "--porcelain", "-b"]
cwd  = <canonical args.path>
stdin: omitted (receipt `stdin` is "")
```

Python control adapter MUST reuse
`grounded-kernel/src/grounded_kernel/plugins/gitops.py:git_status(ctx, path=..., budget=...)`
unchanged, with an adapter `ctx` whose `run(argv, receipts, timeout=None,
cwd=None, env=None)` performs the host/exec callback and whose `respond(payload,
receipts, budget)` returns `payload` to the adapter. No other gitops verb is
exposed in Phase 1.

### 1.3 Adapter payload

All three adapters MUST construct exactly:

```json
{
  "available": <receipt.returncode == 0>,
  "path": "<canonical args.path>",
  "status": "<receipt.stdout>",
  "error": "<receipt.stderr if non-empty else \"git status failed\">"   // only when available is false
}
```

- `error` key is **absent** when `available` is `true`.
- Non-git directory: git exits 128; `available:false`, `status:""`,
  `error`: git's stderr (e.g. `fatal: not a git repository ...`).
- `git` not found on host PATH / failure to spawn: host returns a host/exec
  error with code `UNAVAILABLE` (no receipt is created; see §6.4). Adapter
  propagates that error code.
- Host computes envelope `ok = !payload.contains_key("error")` (mirrors GKH
  `Response.ok`). So a non-git directory yields a completed envelope with
  `ok:false`, a `payload` (with `error`), and a receipt — not a protocol error.

**Intentional deviation from the Python oracle:** the oracle lets a nonexistent
`path` raise `KernelError` via missing-cwd `FileNotFoundError`; protocol v1
returns the structured error `PATH_NOT_FOUND` before invoking the adapter.

### 1.4 Verb manifest content (identical across adapters except adapter fields)

```json
{
  "summary": "git_status(path='.') -> read-only receipted git status (porcelain -b); path must be inside workspace",
  "keywords": ["git", "status", "repository", "working tree", "branch", "dirty", "changes"],
  "input_schema": {
    "type": "object",
    "properties": {
      "path": {"type": "string", "minLength": 1, "default": ".", "description": "Directory inside the workspace to run git status in."}
    },
    "required": [],
    "additionalProperties": false
  },
  "output_schema": {
    "type": "object",
    "properties": {
      "available": {"type": "boolean"},
      "path": {"type": "string"},
      "status": {"type": "string"},
      "error": {"type": "string"}
    },
    "required": ["available", "path", "status"],
    "additionalProperties": false
  },
  "required_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}
}
```

The `*_schema` objects are a JSON-Schema subset: `type`, `properties`,
`required`, `additionalProperties`, `items`, `enum`, `minLength`, `default`,
`description`. No other keywords are used in v1.

---

## 2. Files and wire formats

### 2.1 Adapter descriptor (input to host CLI, `schemas/adapter-descriptor.schema.json`)

```json
{
  "id": "rust-gitops",
  "kind": "wasm",
  "module": "target/wasm32-unknown-unknown/release/gkh_gitops.wasm",
  "source_paths": ["src/lib.rs", "Cargo.toml"]
}
```

```json
{
  "id": "node-gitops",
  "kind": "sidecar",
  "command": ["node", "adapter.mjs"],
  "source_paths": ["adapter.mjs"]
}
```

- `id`: non-empty `[a-z0-9][a-z0-9._-]*`; must equal the adapter's manifest
  `adapter.id` (mismatch -> `PROTOCOL_ERROR`).
- `kind`: `"wasm"` or `"sidecar"`.
  - `wasm` requires `module` (string); `command` forbidden.
  - `sidecar` requires `command` (non-empty array of non-empty strings);
    `module` forbidden.
- **Path resolution:** relative paths in `module`, `source_paths`, and every
  element of `command` that contains `/` are resolved against the **directory
  containing the descriptor file**. `command` elements without `/` (e.g.
  `node`, `git`) are passed to the OS PATH lookup unchanged. The sidecar's own
  process cwd is the descriptor directory. It receives the workspace only
  through `initialize` and host/exec cwd values.
- `source_paths`: non-empty array of strings; used by the static source-audit
  test (resolved relative to descriptor dir). Unknown top-level keys are
  invalid (exit 2).

### 2.2 Policy (`schemas/policy.schema.json`)

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "workspace": "/abs/path/to/workspace",
  "permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
  "limits": {
    "init_timeout_ms": 2000,
    "invoke_timeout_ms": 10000,
    "exec_timeout_ms": 5000,
    "max_output_bytes": 1048576,
    "wasm_fuel": 50000000,
    "wasm_memory_bytes": 16777216
  },
  "allowed_verbs": ["git_status"],
  "task_hints": ["git", "status"]
}
```

- `workspace`: non-empty string; relative paths resolve against the **policy
  file's directory**; must exist and be a directory. Canonicalized once at
  load. Invalid -> CLI exit 2.
- `permissions`: exactly the four keys. `exec` is an array of executable
  basenames (non-empty, must not contain `/` or whitespace). In v1
  `fs_read`, `fs_write`, `network` MUST be empty arrays; a non-empty value is
  an unsupported policy and exits 2 (no fs/network broker exists in v1, so
  granting them is refused rather than silently ignored).
- `limits`: all six keys required, positive integers. Ranges:
  `init_timeout_ms` 1..60000; `invoke_timeout_ms` 1..600000;
  `exec_timeout_ms` 1..600000; `max_output_bytes` 1..67108864;
  `wasm_fuel` 1..10000000000 (u64); `wasm_memory_bytes` 65536..1073741824.
- `allowed_verbs`: non-empty array of unique non-empty strings.
- `task_hints`: optional array of strings; reserved, ignored in v1. Unknown
  top-level keys invalid (exit 2).

### 2.3 Adapter manifest (`schemas/manifest.schema.json`)

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "adapter": {"id": "python-gitops", "language": "python", "transport": "stdio-jsonrpc"},
  "verbs": {
    "git_status": {
      "summary": "git_status(path='.') -> ...",
      "keywords": ["git", "status", "repository", "working tree", "branch", "dirty", "changes"],
      "input_schema": { "...": "..." },
      "output_schema": { "...": "..." },
      "required_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []}
    }
  },
  "requested_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
  "limits": {"max_output_bytes": 1048576}
}
```

- `language` ∈ `python|javascript|rust`; `transport` ∈
  `stdio-jsonrpc|wasm-core` (sidecars use `stdio-jsonrpc`, WASM uses
  `wasm-core`).
- `verbs`: object mapping verb name to descriptor with exactly the keys shown.
- `requested_permissions`: exact four keys, arrays of strings. Must be
  **subset** of `policy.permissions` (set inclusion per key).
- Each verb's `required_permissions` must be a subset of
  `requested_permissions`.
- `limits` must contain exactly `max_output_bytes`, a positive integer `<=
  policy.limits.max_output_bytes`.
- Any manifest validation failure (wrong `protocol_version` keys, missing
  fields, id mismatch, permissions overreach, verbs outside `allowed_verbs`?)
  maps as follows: shape/version/id failures -> `PROTOCOL_ERROR`;
  permissions or manifest-limit overreach -> `CAPABILITY_DENIED` with a
  `permission_denied` event (`permission`: offending key, `target`: offending
  entry). Manifest verbs need not all be in `policy.allowed_verbs`; a verb
  outside `allowed_verbs` fails at invoke time with `CAPABILITY_DENIED`.

### 2.4 Discovery catalog (`schemas/discovery.schema.json`)

Produced by `discover`. Compact, model-facing:

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "adapter_id": "rust-gitops",
  "language": "rust",
  "transport": "wasm-core",
  "verbs": [
    {
      "name": "git_status",
      "summary": "...",
      "keywords": ["git", "status", "..."],
      "required_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
      "input_schema": { "...": "..." }
    }
  ],
  "requested_permissions": {"exec": ["git"], "fs_read": [], "fs_write": [], "network": []},
  "filtered": false,
  "token_estimate": 0,
  "estimate_method": "canonical compact JSON UTF-8 bytes // 4"
}
```

- Omits `output_schema` and manifest `limits` (available via the full manifest).
- `token_estimate = estimate(catalog_without_token_estimate)` (so the estimate
  covers `estimate_method` and everything else in the emitted object).
- `--task <text>` filtering algorithm (exact):
  1. `tokens =` lowercase alphanumeric runs of length >= 3 in `text`
     (`[a-z0-9]+` after lowercasing, split on anything else), deduplicated,
     order irrelevant.
  2. A verb matches iff some token is a substring of the verb's `name`,
     `summary`, or any entry of `keywords` (all lowercased).
  3. If the matched set is non-empty: `verbs =` matched verbs in manifest key
     order (manifest keys sorted lexicographically; v1 has one verb), and
     `filtered = true` (true whenever `--task` was supplied, even if fallback
     occurred). If no verb matches: include all verbs, `filtered = true`.
  4. Without `--task`: include all verbs, `filtered = false`.
- Verb entries are emitted with exactly the keys shown.

### 2.5 Host invocation request to adapter

Sidecar `invoke` params and WASM `gkh_call` request JSON both use:

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "verb": "git_status",
  "args": {"path": "/canonical/abs/path"},
  "budget": 400
}
```

`budget` is informational for adapters (they MUST NOT truncate; host enforces
budget on the returned payload). WASM `gkh_call` request includes the same four
fields.

---

## 3. Transports and lifecycle

Lifecycle for every invocation: load descriptor/policy -> adapter
`manifest` -> validate manifest -> `initialize` -> host argument validation ->
`invoke` -> wrap envelope -> `shutdown` (host sends for sidecars; drops WASM
instance). `discover` stops after manifest validation. `health` may be called
after `initialize` (conformance does so).

### 3.1 Sidecar: JSON-RPC 2.0 over line-delimited stdio

- Framing: UTF-8, one JSON-RPC object per `\n`-terminated line. Host emits
  compact JSON + `\n`. Adapter accepts `\n` or `\r\n`. Any line > 8388608 bytes
  is a `PROTOCOL_ERROR` (host kills sidecar). Blank lines are ignored.
- **Stdout purity:** stdout carries only JSON-RPC messages. No logs, banners, or
  pretty-printed multi-line JSON. Diagnostics go to stderr (free-form; host
  captures/surfaces only in `PROTOCOL_ERROR` messages, not in envelope stdout).
- **ID spaces and collisions:** host->adapter request ids are non-negative
  integers starting at 1, incremented per request. Adapter->host callback
  request ids are strings of the form `"cb-<n>"` (`n` starting at 1 per
  adapter process). Because the two directions use disjoint id types (integer
  vs `"cb-"` string), an id can never be ambiguous. A response (`result` or
  `error`) is routed by the peer that has an outstanding request with that
  exact id; responses never carry `method`. A message with an unknown id is
  ignored (logged to stderr). An adapter that sends a request id that is an
  integer, or a host request id that is a string, is a `PROTOCOL_ERROR`.
- **Concurrency:** at most one host request outstanding at a time and at most
  one callback outstanding from the adapter. While waiting for `invoke`'s
  response the host serves incoming `host/exec` requests synchronously on the
  same loop (single-threaded is sufficient). Adapter must fully read each line
  and write each response atomically (single write + newline).
- **JSON-RPC errors:** standard codes `-32700` parse error, `-32600` invalid
  request, `-32601` method not found, `-32602` invalid params, `-32603`
  internal error. Application errors use `-32000` with
  `data: {"code": "<ERROR_CODE>"}` and `message: "<ERROR_CODE>: <human text>"`
  (host/exec denials from host use `-32001` with the same `data` shape).
- **Methods (host -> adapter):**

  | method | params | result |
  | :--- | :--- | :--- |
  | `manifest` | `{}` | manifest object (§2.3) |
  | `initialize` | `{"protocol_version":"gkh-adapter/1.0","workspace":"<canonical>","permissions":{...},"limits":{...}}` | `{"ok":true,"protocol_version":"gkh-adapter/1.0","adapter_id":"<id>"}` |
  | `invoke` | `{"protocol_version":"gkh-adapter/1.0","verb":"git_status","args":{...},"budget":400}` | `{"payload":{...}}` or error |
  | `health` | `{}` | `{"ok":true,"adapter_id":"<id>"}` |
  | `shutdown` | `{}` | `{"ok":true}` then adapter exits 0 promptly (host waits 200 ms, then kills process group) |
  | `cancel` (notification, no `id`) | `{"id":<host request id to cancel>}` | none; best-effort (§7) |

  Adapter must reject `invoke` before `initialize` with error code
  `PROTOCOL_ERROR`; `manifest` is idempotent; unknown methods -> `-32601`
  with `data.code = "UNKNOWN_METHOD"` (host maps to `PROTOCOL_ERROR`).
  `initialize` with a different `protocol_version` must fail with
  `PROTOCOL_ERROR`.
- **Callback (adapter -> host):** method `host/exec`, params:

  ```json
  {"argv": ["git", "status", "--porcelain", "-b"], "cwd": "/canonical/abs/path"}
  ```

  Allowed keys: `argv` (required, non-empty array of non-empty strings), `cwd`
  (optional string; omitted/default = canonical workspace), `stdin` (optional
  string; omitted = no stdin piped, receipt `stdin` = `""`). Unknown keys or
  bad types -> JSON-RPC error `-32602` `data.code = "INVALID_ARGS"`.
  No environment or shell is supported (`argv` is executed directly, never via
  a shell).
  - Success (command was executed, regardless of exit code):
    `{"ok":true,"receipt":<sealed CommandReceipt §5>}`.
  - Denied or not executable: JSON-RPC error `-32001` with `data.code` ∈
    `{"CAPABILITY_DENIED","PATH_OUTSIDE_WORKSPACE","PATH_NOT_FOUND",
    "INVALID_ARGS","UNAVAILABLE"}`, `message = "<CODE>: <text>"`; **no
    receipt is created**; denial events are appended to the host's in-flight
    provenance (§6.3).
  - The adapter MUST propagate a callback error as its own `invoke` error
    with the same `code` and message text; it MUST NOT convert a denial into a
    payload. An adapter that swallows a denial is non-conformant (tested by
    the fixture `denied_exec` under policy `no_git`, and by the production
    adapters under policy `no_git`, where manifest overreach is caught earlier
    with the same `CAPABILITY_DENIED` envelope).

  Params/results of all methods are JSON objects. Invalid JSON-RPC envelope
  from the adapter (missing `jsonrpc:"2.0"`, wrong id, result not object where
  required) -> host error `PROTOCOL_ERROR`.

### 3.2 WASM: core WebAssembly ABI (normative for Phase 1)

The WIT file `phase1/wit/adapter.wit` is the normative capability interface.
Phase 1 uses a **core-WASM JSON ABI** that is semantically equivalent (same
methods, same JSON shapes, same error codes) because the component-model
toolchain is not required and must build offline. Future component-model
migration maps the WIT functions 1:1 onto the ABI functions below.

**Module requirements:** module target `wasm32-unknown-unknown`, no WASI
(`wasi_snapshot_preview1`) imports, no host imports other than the four in
module `"gkh"` below. Rust guest must use `#![no_std]`-compatible/panic=abort
setup (`crate-type = ["cdylib"]`, `panic = "abort"`), no `std`, or an allocator
that uses only `memory.grow`. Memory export named `memory` required.

**Exports (guest -> host):**

```text
alloc(len: u32) -> u32                 ;; allocate len bytes; 0 on failure
dealloc(ptr: u32, len: u32)            ;; free block returned by alloc (or by gkh_call)
gkh_manifest() -> u64                  ;; packed (ptr<<32)|len of manifest JSON bytes
gkh_init(ptr: u32, len: u32) -> u64    ;; init params JSON -> result JSON
gkh_call(ptr: u32, len: u32) -> u64    ;; invoke request JSON -> response JSON
```

- Packed return `u64`: low 32 bits = byte length, high 32 bits = pointer
  (`(ptr as u64) << 32 | (len as u64)`). `ptr=0,len=0` denotes the empty
  string. Returned buffers stay valid until the host calls
  `dealloc(ptr, len)`; the host always calls `dealloc` after copying.
- The host writes request bytes into guest memory obtained via `alloc(len)`
  (may call `alloc` once per call; host frees with `dealloc(ptr,len)` after
  `gkh_call`/`gkh_init` returns). `alloc` returning 0 -> `LIMIT_EXCEEDED`.
- `gkh_manifest()` takes no input. Returned JSON is the manifest object (§2.3).
- `gkh_init(ptr,len)` input is the same params JSON as sidecar `initialize`;
  output JSON is `{"ok":true,"protocol_version":"gkh-adapter/1.0","adapter_id":"<id>"}`
  or `{"ok":false,"error":{"code":"...","message":"..."}}`.
- `gkh_call(ptr,len)` input is the invoke request JSON (§2.5). Output JSON:

  ```json
  {"ok": true, "payload": { ... }}
  ```
  or
  ```json
  {"ok": false, "error": {"code": "CAPABILITY_DENIED", "message": "..."}}
  ```

  `error.code` must be an error code from §8; unknown/missing code ->
  `ADAPTER_ERROR`.
- Any malformed/oversized output, out-of-bounds ptr/len, trap, or non-JSON
  output -> host error `ADAPTER_ERROR` (trap from fuel/memory -> see §7).

**Imports (host -> guest), module `"gkh"` only:**

```text
gkh_host_exec(ptr: u32, len: u32) -> u32          ;; params JSON -> handle (>0) or 0
gkh_host_handle_len(handle: u32) -> u32           ;; response JSON byte length
gkh_host_handle_read(handle: u32, ptr: u32, len: u32) -> u32  ;; copy into guest memory; returns bytes copied
gkh_host_handle_drop(handle: u32)                 ;; release handle
```

- `gkh_host_exec` input: same params JSON as sidecar `host/exec` (§3.1), read
  from guest linear memory `ptr..ptr+len`. Returns a positive handle id. On
  invalid request/denial/unavailable, it does **not** trap: return 0 and make
  an error JSON available through a handle too? **Exact rule:** `gkh_host_exec`
  always returns a handle `>0` whose response JSON is either
  `{"ok":true,"receipt":{...}}` or `{"ok":false,"error":{"code":"...","message":"..."}}`;
  it returns `0` only if the host cannot allocate a handle or `ptr/len` is
  out of bounds. This mirrors the sidecar callback result/error in one JSON
  envelope so the guest has a single parsing path: success envelope =
  sidecar `result`, failure envelope = `{"ok":false,"error":<error.data + message>}`
  where `error.message` is the human text after `"<CODE>: "` if present.
- `gkh_host_handle_len(handle)` returns length of the handle's response JSON;
  invalid handle -> 0.
- `gkh_host_handle_read(handle, ptr, len)` copies `min(len, remaining)` bytes
  from the start of the handle payload into guest memory at `ptr` (host checks
  bounds against guest memory size; out-of-bounds -> trap? Host returns 0
  bytes / traps as `ADAPTER_ERROR`). Guest allocates `len = handle_len(handle)`
  first and calls read once; partial reads are allowed, guest loops.
- `gkh_host_handle_drop(handle)` invalidates the handle; guest MUST drop every
  handle it obtains from `gkh_host_exec` (including error envelopes) before
  returning from `gkh_call`. Host frees any leaked handles after the call.
- Guest behavior: parse host response; on `ok:false` return
  `{"ok":false,"error":<error>}` from `gkh_call`; on `ok:true` build payload
  per §1.3 and return `{"ok":true,"payload":...}`.

**Import validation:** at module load the host enumerates the module's
imports; any import whose module name is not `"gkh"` or whose name is not one
of the four above -> refuse to run with `ADAPTER_ERROR` (message includes the
forbidden module/name), and for CLI this is emitted as an error envelope on
`invoke` (exit 0). No WASI linking is provided.

**Health (WASM):** host-synthesized after `gkh_init` succeeds:
`{"ok":true,"adapter_id":"<id>"}`.
**Shutdown (WASM):** host drops the instance/store.

---

## 4. Host callbacks / permission enforcement

### 4.1 `host/exec` validation (exact order)

For every `host/exec` (sidecar) or `gkh_host_exec` (WASM):

1. Params must be a JSON object with only `argv`, optional `cwd`, optional
   `stdin`; `argv` non-empty array of non-empty strings (no NUL);
   `cwd` string; `stdin` string. Violation -> `INVALID_ARGS` (sidecar error
   `-32602`; WASM error envelope) — no event? Record event only for policy
   denials; malformed requests are protocol errors, not denials.
2. `argv[0]` must be an exact element of `policy.permissions.exec`. If not:
   `CAPABILITY_DENIED`; append event
   `{"type":"permission_denied","permission":"exec","target":argv[0],"verb":<in-flight verb>,"message":"executable not allowed by policy"}`.
3. Resolve `cwd` (default canonical workspace): relative cwd resolves against
   canonical workspace; canonicalize (follow symlinks). Not found ->
   `PATH_NOT_FOUND`. Not a directory -> `INVALID_ARGS`. Canonical result not
   inside canonical workspace -> `PATH_OUTSIDE_WORKSPACE`; append event
   `{"type":"permission_denied","permission":"exec","target":<raw cwd>,"verb":<in-flight verb>,"message":"cwd outside workspace"}`.
4. Execute with no shell: `argv` direct; cwd = canonical cwd; environment =
   host's inherited environment plus overrides `LC_ALL=C`,
   `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`; stdin = piped bytes of
   `stdin` when provided (receipt `stdin` = exact string, `""` if omitted);
   child in its own process group/session. Timeout = `policy.limits.exec_timeout_ms`.
5. Missing executable (PATH lookup failure) -> `UNAVAILABLE`, no receipt. Do
   not fall back to shell.
6. Output capture: read stdout/stderr concurrently; keep at most
   `policy.limits.max_output_bytes` bytes of each stream (prefix), continue
   draining and discarding the rest so the child cannot deadlock. Decode
   UTF-8 lossily (`String::from_utf8_lossy`). No truncation marker is added to
   receipt output.
7. Timeout: at `exec_timeout_ms`, SIGKILL the process group, reap, set
   `returncode = -1`, `timed_out = true`, and append to captured stderr:
   `\n[grounded-kernel] TIMEOUT after {seconds}s; output above is partial.`
   where `seconds` is `exec_timeout_ms / 1000` formatted as an integer when
   divisible by 1000 (e.g. `5`) or decimal otherwise (e.g. `0.5`). Record
   receipt. Return success `{"ok":true,"receipt":...}` (a timeout is a result).
8. Otherwise record receipt with actual `returncode` (negative signal codes
   preserved as-is; on Unix if killed by signal use `128+signal`? **Exact:**
   use the raw `status.code()` if present, else `-1` for signals), seal it
   (§5), return `{"ok":true,"receipt":...}`.

There are no callbacks for filesystem read/write or network in v1. Any manifest
requesting them is denied at manifest validation; no adapter API exists to
attempt them.

### 4.2 Receipts and seal (must match GKH oracle byte-for-byte)

Fields (exact names/types/order irrelevant; canonical JSON sorts keys):

| field | type | meaning |
| :--- | :--- | :--- |
| `argv` | array of strings | exact argv executed |
| `cwd` | string | canonical absolute cwd |
| `returncode` | integer | process exit code, `-1` on timeout/unavailable-signal |
| `stdout` | string | captured stdout (lossy UTF-8, capped) |
| `stderr` | string | captured stderr (lossy UTF-8, capped; timeout marker appended) |
| `started_at` | string | ISO-8601 UTC with microseconds: `YYYY-MM-DDTHH:MM:SS.ffffff+00:00` |
| `duration_ms` | integer | monotonic elapsed ms, floor, >= 0 |
| `timed_out` | boolean | true iff exec timeout fired |
| `stdin` | string | exact stdin text, `""` if none |
| `sha256` | string | 64 lowercase hex, seal |
| `prev_sha256` | string | previous receipt's `sha256` in this response chain, else `""` |

Seal algorithm (identical to `CommandReceipt.seal`):

```python
body = {
  "argv": list(argv), "cwd": cwd, "returncode": returncode,
  "stdout": stdout, "stderr": stderr, "started_at": started_at,
  "duration_ms": duration_ms, "timed_out": timed_out, "stdin": stdin,
  "sha256": "", "prev_sha256": prev_sha256,
}
sha256 = hashlib.sha256(canonical_json(body).encode("utf-8")).hexdigest()
```

- `started_at` is captured before spawning; `duration_ms` measured around
  spawn+communicate.
- **Chain scope:** `prev_sha256` is `""` for the first receipt of each response
  envelope; each subsequent receipt in `provenance.commands` uses the previous
  receipt's `sha256`. Chains reset per invocation/response, never persist
  across invocations.
- Receipts are never truncated or modified by budget enforcement.

### 4.3 Structured events

`provenance.events` is always an array (possibly empty). Only event type in
v1: `permission_denied`:

```json
{"type":"permission_denied","permission":"exec|fs_read|verb|...","target":"<string>","verb":"git_status","message":"<human text>"}
```

Events are appended for: manifest permission/limit overreach (`permission` =
offending permission key or `"limits"`), verb not in `allowed_verbs`
(`permission:"verb"`), exec allowlist denial (`permission:"exec"`), cwd outside
workspace (`permission:"exec"`, target = raw cwd), `path` outside workspace at
argument validation (`permission:"fs_read"`, target = raw path). Denials never
create receipts.

---

## 5. Response envelope (`schemas/response.schema.json`)

Success or domain-payload envelope (`payload` present):

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "adapter_id": "rust-gitops",
  "verb": "git_status",
  "ok": true,
  "payload": {"available": true, "path": "/abs/ws", "status": "## main\n"},
  "budget": 400,
  "token_estimate": 12,
  "estimate_method": "canonical compact JSON UTF-8 bytes // 4",
  "truncated": false,
  "provenance": {
    "commands": [ /* receipts (may be empty only if no command ran) */ ],
    "events": [],
    "timestamp": "2026-12-14T12:00:00.123456+00:00",
    "workspace": "/abs/ws",
    "adapter": {"id": "rust-gitops", "language": "rust", "transport": "wasm-core", "kind": "wasm"}
  }
}
```

Protocol/host error envelope (`error` present, `payload` absent):

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "adapter_id": "node-gitops",
  "verb": "git_status",
  "ok": false,
  "error": {"code": "CAPABILITY_DENIED", "message": "executable not allowed by policy", "target": "git"},
  "budget": 400,
  "token_estimate": 0,
  "estimate_method": "canonical compact JSON UTF-8 bytes // 4",
  "truncated": false,
  "provenance": {
    "commands": [],
    "events": [{"type":"permission_denied","permission":"exec","target":"git","verb":"git_status","message":"executable not allowed by policy"}],
    "timestamp": "...",
    "workspace": "/abs/ws",
    "adapter": {"id":"node-gitops","language":"javascript","transport":"stdio-jsonrpc","kind":"sidecar"}
  }
}
```

Rules:

- `ok`: for payload envelopes, `ok = !payload.has("error")` (so non-git
  `available:false` yields `ok:false` with payload+receipts). For error
  envelopes `ok:false` and `error` is present.
- `payload` present iff the verb executed and returned a JSON object. A
  non-object / missing payload -> `PROTOCOL_ERROR` error envelope.
- `error` object: `code` (enum §8), `message` (non-empty string), optional
  `target` (string), optional `details` (object). Error envelope
  `token_estimate = 0`, `truncated = false`, no `truncation_note`.
- `provenance.commands`: all receipts recorded before the outcome (for
  `TIMEOUT` mid-callback, any completed receipts plus, if a command was
  in-flight and killed, its killed receipt). `provenance.events` always
  present. `provenance.timestamp` is ISO-8601 UTC microseconds `+00:00` at
  envelope assembly. `provenance.workspace` is canonical workspace.
  `provenance.adapter` always has `id`, `language`, `transport`, `kind`;
  `language`/`transport` come from the manifest (if manifest failed to load,
  use `"unknown"` and `kind` from descriptor).
- Top-level fields always present: `protocol_version`, `adapter_id`, `verb`
  (string, or `null` for discover-level errors), `ok`, `budget`,
  `token_estimate`, `estimate_method`, `truncated`, `provenance`.
  `truncation_note` is present iff `truncated == true`. When truncation occurs,
  the marker is added to `payload` (`truncated` + `truncation_note`) and the
  same `truncation_note` string is mirrored at top level to satisfy the
  response envelope contract/shared conformance expectations.
- `adapter_id` is the descriptor id when manifest wasn't available, otherwise
  the validated manifest id (they must match).

### 5.1 Budget and truncation algorithm (exact)

Applied by the host to a successful payload object only; default budget 400,
CLI `--budget` integer in `1..=1000000` (out of range -> CLI exit 2).

`shrink(payload, budget)`:

```
truncated = false
repeat up to 100000 times:
  if estimate(payload) <= budget: break
  find the longest list in payload:
    depth-first pre-order over the JSON value; object keys visited in
    lexicographic order; keep first list encountered whose length is
    strictly greater than the current best length; lists inside arrays and
    objects are both traversed.
  if best list exists and len > 1:
    pop its last element; truncated = true; continue
  find the longest string value (by Unicode code point length) excluding
  strings stored under the key "truncation_note" in any object:
    same traversal order; keep first string strictly longer than best.
  if best string exists and length > 80:
    replace with its first floor(len/2) code points; truncated = true; continue
  break
return truncated
```

`enforce_budget(payload, budget)`:

```
truncated = shrink(payload, budget)
if truncated:
  payload["truncated"] = true
  payload["truncation_note"] = "payload exceeded budget={budget} tokens (canonical compact JSON UTF-8 bytes // 4 — heuristic chars-to-tokens estimate); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest."
  shrink(payload, budget)      # second pass absorbs marker cost
```

Then `token_estimate = estimate(payload)` computed on the final payload
(including `truncated`/`truncation_note`). `truncated` in the envelope equals
the returned flag. Best-effort floor: a tiny budget may still be exceeded by
the marker and remaining minimum content; that is reported honestly via
`truncated: true` and the marker. Lists of length 1 are not popped (only
`len > 1`); strings of length <= 80 are not shortened. Payload keys added by
truncation are part of `payload`; the top-level `truncation_note` is a
convenience mirror of `payload.truncation_note` (and is absent otherwise).

**Intentional difference from the Python oracle:** GKH's oracle estimates with
`json.dumps(payload)` default separators (with spaces) and `ensure_ascii=True`;
protocol v1 uses compact separators for `estimate` and uses
`len(canonical_json(payload)) // 4`. The shrink algorithm (list-pop last,
string halve, marker text wording apart from the method string) is otherwise
structurally identical. `estimate_method` string is exactly
`"canonical compact JSON UTF-8 bytes // 4"`.

---

## 6. Timeouts and cancellation

- Host enforces per-request deadlines: `manifest`: `init_timeout_ms`;
  `initialize`: `init_timeout_ms`; `health`: `init_timeout_ms`; `invoke`:
  `invoke_timeout_ms` total wall-clock from writing `invoke` (or entering
  `gkh_call`) until the adapter result/error is received, **including** time
  spent in callbacks. Each `host/exec` also has its own `exec_timeout_ms`
  sub-timeout; a command that hits `exec_timeout_ms` is a normal receipt with
  `timed_out:true` (not an invoke timeout). If the invoke deadline expires
  while a command is running, kill the command process group AND the sidecar
  process group / trap the WASM instance; record an in-flight command receipt
  with `returncode:-1`, `timed_out:true`, and stderr with the §4.1(7) timeout
  marker using the effective timeout value `invoke_timeout_ms/1000`.
- On invoke timeout, emit error envelope `TIMEOUT`, `ok:false`, with receipts
  collected so far; sidecar is killed (SIGKILL process group). A subsequent
  invocation on the same process is impossible; the CLI exits after emitting.
- Adapter-requested cancellation: host may send `cancel` notification for an
  in-flight id before the deadline (v1 CLI does not send it; kept for future
  interactive hosts). Adapters should stop work and may respond with error
  code `TIMEOUT`/`CANCELLED`; host still enforces the deadline regardless.
  `CANCELLED` is a valid error code but no CLI path produces it in Phase 1.
- WASM: `wasmtime` store fuel reset to `policy.limits.wasm_fuel` before
  `gkh_init` and before each `gkh_call`; memory limited to
  `policy.limits.wasm_memory_bytes` via `StoreLimits`. Fuel exhaustion trap ->
  error `LIMIT_EXCEEDED`. Wall-clock deadline via engine epoch interruption
  (e.g., host timer thread incrementing epoch every 10 ms with
  `set_epoch_deadline(ceil(remaining_ms/10))`) -> error `TIMEOUT`. Any other
  trap -> `ADAPTER_ERROR`.
- Adapter startup/handshake failures: cannot spawn -> `UNAVAILABLE`; crash /
  EOF / malformed line -> `PROTOCOL_ERROR` (if process not yet initialized:
  `PROTOCOL_ERROR`); hung handshake -> `TIMEOUT`.

---

## 7. Error codes

| code | when |
| :--- | :--- |
| `UNKNOWN_VERB` | verb not present in the adapter manifest (after manifest loaded) |
| `INVALID_ARGS` | bad CLI-free invocation args against verb input schema (wrong type, unknown key, empty path, NUL, not a directory); malformed callback params |
| `PATH_NOT_FOUND` | `path` or `cwd` does not exist |
| `PATH_OUTSIDE_WORKSPACE` | canonical `path` or `cwd` outside canonical workspace (symlink escapes included) |
| `CAPABILITY_DENIED` | verb not in `allowed_verbs`; manifest permissions/limits overreach; `argv[0]` not in `permissions.exec` |
| `TIMEOUT` | invoke/init/handshake deadline exceeded |
| `LIMIT_EXCEEDED` | WASM fuel or memory exhausted; response/output limits |
| `ADAPTER_ERROR` | adapter raised/returned malformed result, guest trap (non-fuel/timeout), forbidden WASM import, unexpected adapter failure |
| `PROTOCOL_ERROR` | malformed JSON-RPC/manifest/descriptor version, id mismatch, bad framing, decode failure, invalid adapter response shape, id collision rule violation, bad BigInt/line overflow |
| `UNAVAILABLE` | sidecar executable not spawnable, WASM module missing/unreadable, brokered executable missing on PATH |
| `CANCELLED` | reserved: host-requested cancel completed (not produced by Phase 1 CLI) |

Unknown adapter-supplied code -> `ADAPTER_ERROR`. Error `message` is
human-readable; for propagated callback errors it is the text after
`"<CODE>: "` if the adapter preserved the prefix, otherwise the adapter's text.

---

## 8. CLI contract (`gkh-adapter-host`)

Global: `--version` prints exactly
`gkh-adapter-host 0.1.0 (gkh-adapter/1.0)\n` and exits 0.

### 8.1 `discover`

```
gkh-adapter-host discover --adapter <descriptor.json> --policy <policy.json> [--task <text>]
```

Writes one line: canonical JSON of discovery catalog (§2.4) + `\n`. Exit 0 on
catalog. On adapter/manifest/policy-enforcement failure after CLI inputs load,
writes the error envelope (§5) with `verb:null` and exits 0 (same "envelope
emitted" rule); CLI/descriptor/policy load/validation failures exit 2 with a
single-line message on stderr and nothing on stdout.

### 8.2 `invoke`

```
gkh-adapter-host invoke --adapter <descriptor.json> --policy <policy.json> \
  --verb git_status --args '<json>' [--budget N]
```

- `--args` is JSON; must parse to an object (else exit 2). Default budget 400.
- Writes one line: canonical JSON of the response envelope + `\n`.
- **Exit codes:**
  - `0`: a well-formed response envelope was written to stdout — includes
    payload envelopes with `ok:true` or `ok:false` (non-git repo,
    `available:false`) and error envelopes (`CAPABILITY_DENIED`,
    `UNKNOWN_VERB`, `INVALID_ARGS`, `PATH_OUTSIDE_WORKSPACE`,
    `PATH_NOT_FOUND`, `TIMEOUT`, `LIMIT_EXCEEDED`, `ADAPTER_ERROR`,
    `PROTOCOL_ERROR`, `UNAVAILABLE`). The envelope's `ok` field carries the
    outcome.
  - `2`: CLI/input error before adapter execution: unknown subcommand/flag,
    missing flag, unreadable/invalid descriptor or policy JSON, invalid
    `--args` JSON, invalid `--budget`. Message on stderr, stdout empty.
  - `1`: internal host failure (e.g., cannot write stdout, panic) — stderr
    only; never emit partial JSON.

### 8.3 `bench`

```
gkh-adapter-host bench --adapter <descriptor.json> --policy <policy.json> \
  --verb git_status --args '<json>' [--budget N] --iterations N
```

- `N` integer `1..=10000` (else exit 2). A single adapter process/instance is
  created and reused across all iterations:
  - `manifest_ms`: wall-clock ms (f64, microsecond precision rounded to 3
    decimals) for the single `manifest` call (includes startup/spawn or
    wasm compile+instantiate).
  - `init_ms`: wall-clock ms for `initialize` / `gkh_init`.
  - `invoke_ms`: array of N wall-clock ms values, each for one full host
    invocation (send invoke through envelope assembly, including budget). The
    same verb/args/budget are reused each time; workspace state may change
    between iterations only if the caller changes it concurrently (bench does
    not mutate).
- Output one line canonical JSON (floats allowed in bench output):

```json
{
  "protocol_version": "gkh-adapter/1.0",
  "adapter_id": "node-gitops",
  "verb": "git_status",
  "iterations": 5,
  "manifest_ms": 123.456,
  "init_ms": 0.789,
  "invoke_ms": [12.1, 11.8, 12.0, 11.9, 12.2],
  "summary": {"min_ms": 11.8, "max_ms": 12.2, "mean_ms": 12.0, "median_ms": 12.0, "p95_ms": 12.2, "total_ms": 60.0},
  "runs": [{"invoke_ms": 12.1, "ok": true, "truncated": false, "error_code": null}],
  "ok_count": 5,
  "error_count": 0,
  "shutdown_ms": 0.123
}
```

  - `errors` in runs: `error_code` is null on payload envelope else the
    envelope error code. `ok_count` counts runs with `ok:true`; `error_count`
    counts all others. Summary computed over `invoke_ms`; `median_ms` average
    of two middle values for even N; `p95_ms` nearest-rank
    `sorted[ceil(0.95*N)-1]`; floats rounded to 3 decimals.
  - After the loop the host calls `shutdown` and measures `shutdown_ms`
    (WASM: drop instance; may be 0.0).
  - Any envelope-level failure during iterations is counted in `runs`, not a
    fatal CLI error, as long as the adapter handshake succeeded. If handshake
    fails, emit an error envelope (`verb` set, `iterations`? no — stdout must
    be bench JSON): bench writes `{"protocol_version":"gkh-adapter/1.0",
    "adapter_id":..., "verb":..., "iterations":0, "error":{"code":...,
    "message":...}, "manifest_ms":..., "init_ms":..., "invoke_ms":[]}` and
    exits 0. CLI/input errors exit 2 as in §8.2.

### 8.4 `--version`

As above; exit 0.

---

## 9. Security model and honest limits

- Written guarantees (enforced by host): all external processes are brokered
  through `host/exec`/`gkh_host_exec`, passed as direct argv (no shell), cwd
  canonicalized inside workspace, executable allowlisted by exact basename,
  timeout+bounded capture, receipts sealed in the host. Budget/provenance/
  truncation are host-owned. WASM guest has no WASI/fs/net/process imports and
  is fuel/memory/time bounded.
- **Sidecars are cooperative unless OS-sandboxed.** A Python/Node sidecar runs
  as a normal user process and could import `subprocess`, `fs`, `net`, etc.
  directly. Protocol v1 mitigates this with source audit tests (static scan of
  production sidecar source for banned APIs) and by never granting the
  sidecar the workspace path except through host-controlled args/callbacks,
  but it cannot prevent a malicious sidecar from spawning processes or reading
  files. Claims must say "audited cooperative sidecar", not "sandboxed".
  Production hardening (seccomp/landlock/container/namespace) is out of Phase
  1 scope.
- Python adapter reuses the real `gitops.git_status` plugin code; the adapter
  file itself must not import `subprocess`, `socket`, `urllib`, `http`,
  `ctypes`, `multiprocessing`, or call `os.system`/`os.popen`/`os.exec*`.
- Node adapter must not import/use `child_process`, `fs`, `fs/promises`,
  `net`, `http`, `https`, `dgram`, `tls`, `worker_threads`, `vm`, or `fetch`.
  Allowed imports: none required; `node:readline` permitted.
- WASM guest no `std::process`, `std::fs`, `std::net` (no `std` target with
  wasm32-unknown-unknown; only core+alloc as needed) and no imports beyond
  `gkh.*`. Host verifies imports at load.

---

## 10. Host CLI build/environment constraints

- Rust host crate pins `wasmtime = "=27.0.0"` and must build with
  `cargo build --offline` / `cargo test --offline` (registry cache verified for
  wasmtime 27.0.0). Rust 1.99, target `wasm32-unknown-unknown` installed.
- Guest crate builds with `cargo build --release --target
  wasm32-unknown-unknown --offline` (no external crates needed; if a serde
  dependency is used it must already be in the offline cache — prefer
  hand-written JSON or `serde_json` only if verified cached).
- Sidecars: Node v26.12 (`node`), Python at
  `grounded-kernel/.venv/bin/python` (3.15). System `python3` is 3.9 for
  tooling/runner.
