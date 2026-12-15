# GKH Phase 2 Python Plugin Bridge Protocol (`gkh-plugin-bridge/1.0`)

**Status:** Normative for Phase 2. Implementers build the Rust bridge client and
`phase2/bridge/plugin_host.py` exactly against this document and
`phase2/schemas/plugin-bridge.schema.json`. `phase2/PARITY_CONTRACT.md` is the
parent contract for scenario/result/normalization rules.

**Decision:** Phase 2 uses a **persistent Python sidecar** speaking JSON-RPC
2.0 over newline-delimited JSON (NDJSON) on stdio. Embedded CPython is
evaluated in `phase2/bridge/EVAL.md` but is not the Phase 2 implementation.

**Scope:** Real, unmodified plugin modules from
`grounded-kernel/src/grounded_kernel/plugins/`:

- `gitops`: `git_status`, `git_diff`, `git_log` (the guarded `git_commit` is
  callable generically but not exercised in the Phase 2 parity slice)
- `repomap`: `map_repo` (`discover_calibration_pairs` not exercised)
- `ci`: `ci`

`phase2/bridge/plugin_host.py` must import these modules from
`grounded-kernel/src` (via `PYTHONPATH`), not copy or reimplement them. All
external commands requested by plugin code must be brokered through Rust core
`run_command` via `host.exec`; the only process the bridge itself spawns is
this plugin host.

---

## 1. Transport and lifecycle

### 1.1 Framing

- One JSON object per line, UTF-8, `\n` terminated, no embedded literal
  newlines in the JSON (use JSON string escapes). Empty lines ignored.
- Every message validates against `phase2/schemas/plugin-bridge.schema.json`.
- Maximum frame size: 16 MiB (16 * 1024 * 1024 bytes). Exceeding it is a
  protocol error: Rust kills the sidecar and quarantines the target handle
  (reason `plugin host protocol error: frame exceeds 16 MiB`).
- Sidecar diagnostics go to **stderr only** (Rust drains stderr to avoid pipe
  deadlock; may include tail in error reports). stdout is protocol-only.
- JSON-RPC 2.0 ids: Rust→sidecar requests use string ids `"h1"`, `"h2"`, ...;
  sidecar→Rust callback requests use `"c1"`, `"c2"`, ... . One `manifest` or
  `invoke` request is in flight at a time; during it the sidecar may issue any
  number of sequential `host.exec` callbacks.

### 1.2 Launch and shutdown

Rust core spawns the sidecar **lazily** on the first operation that needs the
real Python module: `plugin_manifest` or `plugin_invoke`. `status` /
`verb_list_plugins` use the embedded at-rest registry and must not spawn the
sidecar.

- Command:
  `[<repo>/grounded-kernel/.venv/bin/python, "-u", <repo>/phase2/bridge/plugin_host.py]`
  (no shell; absolute paths; `--oracle-python` in `run_parity`/config may
  substitute the interpreter).
- `cwd` = canonical workspace path `<TMP>/ws`.
- Environment = session environment from `PARITY_CONTRACT.md` §3.2 plus
  `PYTHONPATH=<repo>/grounded-kernel/src` (prepended if a PYTHONPATH exists,
  though scrubbing removes inherited PYTHON*), and
  `PYTHONDONTWRITEBYTECODE=1`, `PYTHONHASHSEED=0`. No other host env leaks.
- stdin/stdout/stderr are pipes; process group/session is separate
  (`process_group(0)`), so Rust can kill the entire sidecar tree on timeout or
  shutdown. Rust waits for process exit at scenario end.
- Shutdown: Rust sends `shutdown` request `{}`; sidecar replies
  `{"ok": true}` and exits 0; Rust closes stdin, waits up to 5 s, then kills
  process group if still alive. On scenario teardown Rust sends shutdown even
  if operations errored.
- Persistent: the same sidecar process serves all plugin operations in the
  kernel session (loaded module state is reused; in-scope plugins are
  stateless). A fresh `run-scenario` / `oracle_runner.py` session gets a fresh
  sidecar/temp root.
- Failure: if the sidecar exits, times out (per-invocation host deadline 120 s
  for instantiation/invocation plus command timeouts), returns malformed
  JSON, or violates framing, the request fails. Rust marks the target plugin
  handle quarantined with reason
  `plugin host protocol error: <detail>`, returns the standard quarantine
  Response for `invoke` (or raises the quarantine path for `manifest`), and
  does not auto-restart in the same session. Honest refusal over silent
  retry/fabrication.

### 1.3 Host/plugin ownership split

| Concern | Owner |
| :--- | :--- |
| At-rest registry (13 plugins), names, purposes, VERBS usage, sorted listing strings | Rust core (`plugins.rs`) and sidecar both read the same source data; parity compares with oracle |
| Handle loaded/quarantined state, lazy load trigger, unknown plugin/verb errors | Rust core |
| Loading real Python modules, `manifest()`/`VERBS` contract validation, calling plugin functions | Sidecar (must match `PluginHandle._load` / `__getattr__`) |
| Executing commands, argv/cwd/env/timeout policy, process-group kill, receipts, seals | Rust core (`host.exec`) |
| `make_response`, budget truncation, estimate, provenance, receipt validation | Rust core only |
| Quarantine refusal Response payload and listing text | Rust core |
| Writing plugin side effects (e.g. `ci` log file under isolated `$HOME`, direct workspace reads in `repomap`) | Real Python plugin code in sidecar (bounded by temp HOME/workspace; not broker-routed because it is not a subprocess) |

---

## 2. Sidecar session context and fake kernel

Every `manifest` and `invoke` request carries:

```json
"session": {
  "workspace": "<TMP>/ws",
  "atheneum_db": "<TMP>/missing_atheneum.db",
  "git_head": "<40-hex or null>",
  "session_id": "ws-session",
  "project": "ws"
}
```

The sidecar constructs a minimal oracle-compatible context for each call:

- `ctx.verb_name = "<plugin>.<verb>"`
- `ctx.config = {}`
- `ctx.kernel` / `ctx._kernel` = fake kernel object with attributes exactly:
  - `_cwd`: workspace absolute string (required by `ci` when `path=None`)
  - `_db`: `None`
  - `_atheneum_db`: absolute path string (or `Path`; plugins compare/exist)
  - `_git_head`: `session.git_head`
  - `_dbs()`: `{"atheneum": session.atheneum_db}` (fresh dict)
  - `_session_id`: `session.session_id`
  - `_project`: `session.project`
  - no other methods used by in-scope plugins; attribute access on missing
    names raises `AttributeError` like a normal object.
- The sidecar process itself runs with cwd = workspace, so `Path(path).resolve()`
  in real plugins resolves relative paths exactly as the oracle runner does
  (oracle runner chdirs to workspace before operations).
- `ctx.respond(payload, receipts, budget)` returns a `BridgeResponse` object
  (see §5) and never runs Python `make_response`/truncation.
- `ctx.run(argv, receipts, timeout=None, cwd=None, env=None)` sends a
  `host.exec` callback (see §4) and returns a real
  `grounded_kernel.receipts.CommandReceipt` constructed from the host's
  receipt JSON, after appending that same object to the caller's `receipts`
  list (matching `PluginContext.run`). The sidecar imports
  `grounded_kernel.receipts.CommandReceipt` and `grounded_kernel.errors.KernelError`
  from the real package for exact field/exception types.

---

## 3. Methods (Rust core → plugin host)

All requests: `{"jsonrpc":"2.0","id":"hN","method":"<name>","params":{...}}`.
Responses: `{"jsonrpc":"2.0","id":"hN","result":{...}}` or
`{"jsonrpc":"2.0","id":"hN","error":{"code":<int>,"message":"<str>","data":{...}?}}`.

### 3.1 `list_plugins`

Params `{}`. Result (does not import plugin modules):

```json
{
  "registry": {
    "<name>": {"module": "<dotted or path>", "purpose": "<str>", "verbs": {"<verb>": "<usage>", ...}}
  },
  "listing": {"<name>": "<name> — <purpose>", ...},
  "count": 13
}
```

- Names sorted lexicographically in both maps; verbs preserve
  `_PLUGIN_REGISTRY` insertion order. Data comes from importing
  `grounded_kernel.plugins._PLUGIN_REGISTRY` (package init only; no plugin
  module import).
- Rust core uses its embedded identical registry for `status`/`list_plugins`
  without starting the sidecar; this method exists for discovery parity checks
  and bridge diagnostics. `list_plugins` response payload token size is
  computed by core `make_response` (`{"plugins": listing, "count": 13}`); see
  `EVAL.md` for measurement expectations.

### 3.2 `manifest` (a.k.a. verbs/load)

Params `{"plugin": "<name>", "session": {...}}`.

Behavior mirrors `PluginHandle._load` with the real module path from the
registry:

1. If no sidecar cache entry: import via `importlib.import_module(module)` for
   dotted modules (or `spec_from_file_location(plugin, path)` if the module
   path ends `.py` or contains `/`). On exception quarantine reason:
   `import of {module_path} failed: {TypeName}: {msg}`.
2. Validate module contract:
   - `manifest` callable must exist; calling it must return dict with non-empty
     `name` and `purpose`; else accumulate
     `"manifest() must return {'name': ..., 'purpose': ...}"` (or
     `"module has no manifest() callable"`).
   - `VERBS` must be non-empty dict mapping verb -> usage string; else
     `"VERBS must be a non-empty dict of verb -> usage line"`.
   - Every `VERBS` key must be a module-level callable; else
     `f"VERBS names with no module-level callable: {missing}"` where `missing`
     is the Python list repr in `VERBS` order.
   - Join accumulated errors with `"; "` prefixed `"contract violation at load: "`.
   - If contract validation itself raises:
     `f"contract validation raised {TypeName}: {msg}"`.
   - Note the oracle's check order: import, then manifest function/purpose,
     then verbs/callables, accumulating errors before failing.
3. Result on loaded:

```json
{
  "plugin": "gitops",
  "status": "loaded",
  "manifest": {"name": "gitops", "purpose": "gitops receipted repository inspection and guarded mutations"},
  "verbs": {"git_status": "git_status(path: str = '.') -> porcelain status with branch info", "...": "..."},
  "quarantine_reason": null
}
```

On quarantine/failure:

```json
{
  "plugin": "gitops",
  "status": "quarantined",
  "manifest": null,
  "verbs": null,
  "quarantine_reason": "<exact reason above>"
}
```

- Subsequent `manifest` for a quarantined plugin returns the same cached
  quarantined result without re-importing (matches sticky handle state).
- Unknown plugin name: JSON-RPC error `code: -32001`, message
  `Unknown plugin '<name>'. Registered plugins: <sorted comma list>`, data
  `{"kind":"unknown_plugin","plugin":name}`. Rust normally checks its registry
  first and raises the same oracle `UnknownVerbError` itself.
- Rust core maps `status: loaded` to handle loaded state, stores the module's
  `manifest` and `verbs` (module's own values, not registry duplicates) and
  sets loaded flag; on `quarantined` sets handle quarantine and exposes the
  listing string. `plugin_manifest` value merges registry fields and loaded
  fields per `PARITY_CONTRACT.md` §4.5.

### 3.3 `invoke`

Params:

```json
{
  "plugin": "gitops",
  "verb": "git_log",
  "verb_name": "gitops.git_log",
  "args": {"path": ".", "limit": 3},
  "budget": 400,
  "session": {...}
}
```

- `args` is the caller's keyword arguments object excluding `budget` (the
  scenario op separates `budget`; scenario validation rejects `budget` inside
  `args`). The sidecar calls
  `fn(ctx, budget=budget, **args)` using the real module-level callable.
- Preconditions: plugin loaded (Rust calls `manifest` first; if quarantined,
  Rust returns quarantine Response without calling `invoke`). If sidecar's
  cache is missing it may perform the same load/validation; on invalid state
  return `-32003`; on unknown verb return `-32002` with message
  `Unknown verb '<verb>' on plugin '<plugin>'.\nValid plugin verbs:\n...` and
  data `{"kind":"unknown_verb","plugin":plugin,"verb":verb,"verbs":{...}}`.
  Rust checks verb membership against its loaded handle verbs and raises
  `UnknownVerbError` with exact oracle message itself before calling sidecar.
- Result shapes:

Success (plugin returned a `BridgeResponse`):

```json
{
  "kind": "response",
  "verb_name": "gitops.git_log",
  "payload": {"available": true, "...": "..."},
  "receipts": [ <CommandReceipt.to_dict() objects from host.exec receipts> ],
  "budget": 400
}
```

- `budget` is the budget argument passed by the plugin to `ctx.respond`
  (normally equals invoke `budget`; Rust uses the descriptor's value exactly
  like oracle `make_response` uses the plugin's respond budget).
- `payload` must be a JSON object/dict; non-object returns
  `kind: "quarantined"` with failure
  `"<plugin>.<verb> returned a response with non-object payload (plugin response payloads must be JSON objects)"`.
- Receipts are the full receipt dicts the plugin passed to `ctx.respond`
  (serialized from real `CommandReceipt` objects). Rust validates every
  descriptor receipt is equal (all 11 fields) to a receipt issued by
  `host.exec` during this invocation and uses the validated receipts, in the
  plugin-provided order, in `make_response(verb_name, payload, receipts, dbs,
  git_head, budget)`. A receipt not issued by this invocation causes
  quarantine with failure
  `"plugin <plugin>.<verb> returned a receipt not issued by the host"`.

Plugin raised an exception or violated the return contract:

```json
{
  "kind": "quarantined",
  "failure": "<exact quarantine reason>"
}
```

- Exception: `f"{plugin}.{verb} raised {type(exc).__name__}: {exc}"`.
  This includes `KernelError` raised by sidecar `ctx.run` when a brokered
  command failed (missing binary, denied policy, etc.).
- Return value not a `BridgeResponse` (including `None`, dict, a real
  `grounded_kernel.responses.Response`, etc.):
  `f"{plugin}.{verb} returned {type(result).__name__}, not a Response; plugin output must flow through ctx.respond() so the provenance and budget machinery applies"`.
- Sidecar marks its cached plugin entry quarantined with that reason (sidecar
  also refuses later invokes; Rust is authoritative for the public refusal).
- Rust sets handle quarantine reason = `failure`, builds the quarantine
  Response from `PARITY_CONTRACT.md` §10 with empty receipts, verb
  `"<plugin>.<verb>"`, budget 300, via core `make_response` (payload is short
  enough never to truncate; still goes through budget machinery).
- Nested protocol errors (invalid JSON, unknown method, invalid params,
  unknown plugin) are JSON-RPC error responses, not `kind: quarantined`;
  Rust maps unknown plugin to its own `UnknownVerbError`. Invalid params
  during invoke (e.g. `TypeError` from plugin calling wrong kwargs) is a
  plugin exception -> quarantined, matching oracle PluginHandle catching all
  `Exception` from `fn(ctx, ...)`.

### 3.4 `shutdown`

Params `{}`. Result `{"ok": true}`; sidecar flushes and exits 0. Rust closes
stdin and reaps process (kill process group after 5 s). No plugin module state
persists across sessions.

---

## 4. Host-brokered callback: `host.exec`

While handling `manifest`/`invoke`, the sidecar may send requests to Rust
core:

```json
{
  "jsonrpc": "2.0",
  "id": "c1",
  "method": "host.exec",
  "params": {
    "invoke_id": "h2",
    "plugin": "gitops",
    "verb": "git_status",
    "argv": ["git", "status", "--porcelain", "-b"],
    "cwd": "<TMP>/ws",
    "timeout": null,
    "env": null
  }
}
```

- `cwd`: the raw value passed by plugin to `ctx.run` (real gitops/repomap
  pass absolute path strings; `ci` passes `str(p)`; `repomap` passes no cwd
  → omit or `null`). `null`/omitted means kernel workspace. Relative paths
  are resolved by Rust against workspace (oracle Popen resolves relative cwd
  against process cwd = workspace).
- `timeout`: raw `timeout` argument passed to `ctx.run` (may be `null`).
  Effective timeout = `timeout` if non-null and non-zero else kernel default
  `60` (matches Python `timeout or self._timeout`). Timeout > `max_timeout_s`
  (900) is denied by policy with broker error.
- `env`: `null`/omitted in scope. Non-null is denied by default policy
  (`allow_env_override = false`).
- `invoke_id` correlates to the in-flight Rust request id; Rust tracks the
  issued receipts for that invocation.

Success response from Rust:

```json
{"jsonrpc":"2.0","id":"c1","result":{"receipt": <CommandReceipt.to_dict()>}}
```

The receipt is produced by core `run_command(argv, canonical_cwd, timeout,
env=None, input_text=None)` with the **session environment** (not the
sidecar's PYTHONPATH-augmented env). `stdin=""`, sealed with
`prev_sha256=""`; duration/started_at real; stdout/stderr full raw text; timed
out returns `returncode:-1, timed_out:true` with exact TIMEOUT stderr marker
(this is a successful `host.exec` result, not a JSON-RPC error — plugins
handle non-zero/timeout receipts as results, matching oracle). Missing
executable / spawn failure follows `run_command` semantics:
`KernelError` is returned as a broker error or as the oracle-equivalent
message so sidecar raises `KernelError` and the plugin invocation quarantines
with reason `... raised KernelError: ...` (see deviation D-04 for policy
denials; in-scope commands exist).

Broker error response (JSON-RPC error from Rust to sidecar):

```json
{
  "jsonrpc": "2.0",
  "id": "c1",
  "error": {
    "code": -32010,
    "message": "<human-readable denial reason>",
    "data": {"kind": "exec_denied", "argv": ["..."], "reason": "<code>"}
  }
}
```

Error codes/reasons:

| code | data.reason | when / message |
| :--- | :--- | :--- |
| -32010 | `executable_not_allowlisted` | `argv[0]` not in policy `allowed_exec`; message `host.exec denied: executable not allowlisted: '<argv0>'` |
| -32010 | `cwd_outside_workspace` | canonical cwd is not workspace or descendant; message `host.exec denied: cwd outside workspace: <canonical-or-raw>` |
| -32010 | `invalid_cwd` | cwd does not exist / canonicalize fails / not directory; message `host.exec denied: invalid cwd: <raw>` |
| -32010 | `env_override_denied` | non-null env and policy forbids; message `host.exec denied: environment override is not allowed by bridge policy` |
| -32010 | `timeout_exceeds_policy` | effective timeout > 900; message `host.exec denied: timeout <n> exceeds bridge policy maximum 900s` |
| -32010 | `invalid_argv` | argv not non-empty array of strings; message `host.exec denied: argv must be a non-empty array of strings` |
| -32011 | `spawn_failed` | missing executable/spawn error; message is the exact `run_command` `KernelError` message when constructible (prefix/hint required; OS error tail normalized) |

On any broker error, sidecar `ctx.run` raises
`grounded_kernel.errors.KernelError(message)`; real plugin code usually does
not catch it, so PluginHandle-equivalent catches it and returns
`kind:"quarantined"` with `... raised KernelError: ...`.

### 4.1 Default bridge policy

```json
{
  "allowed_exec": ["git", "bash"],
  "workspace_containment": true,
  "allow_env_override": false,
  "kernel_timeout_s": 60,
  "max_timeout_s": 900,
  "max_frame_bytes": 16777216,
  "invoke_deadline_s": 120
}
```

- Executable check compares exact `argv[0]` string to `allowed_exec` entries.
  (In-scope plugins call `git` and `bash`; `ci`'s `bash -c <verify_cmd>` then
  executes the scenario-supplied gate command inside the isolated temp
  environment.)
- No shell wrapper is added by the broker; argv is passed to `run_command`
  verbatim.
- `plugin_host.py` itself is trusted host infrastructure, not a brokered
  plugin command. It must not import `subprocess`, `os.system`,
  `os.popen`, `pty`, or `multiprocessing`; add a static test in the CI gate
  that AST-scans `plugin_host.py` and the in-scope real plugin modules for
  direct process-spawn imports/calls (`subprocess`, `os.system`, `os.popen`,
  `os.spawn*`, `posix_spawn`). In-scope modules use only `ctx.run`.
- Filesystem operations from real plugin Python code (repomap scanning,
  ci log writing) are not system-call intercepted; the sidecar runs with
  isolated HOME/temp/workspace and cwd workspace. Do not run untrusted plugin
  code under this boundary; dynamic `register_plugin_code` is out of Phase 2
  scope (gap G-03).
- Sidecar process deadline: Rust accepts `manifest`/`invoke` response within
  120 s wall clock (including all `host.exec` waits; individual exec timeout
  <= 900 s but scenario fixtures stay well under). On expiry: kill process
  group, quarantine target plugin with `plugin host protocol error: request timed out`.

### 4.2 `ctx.run` sidecar behavior (exact)

1. Validate `env is None` (in-scope); send `host.exec` with raw `argv`, `cwd`,
   `timeout`, `env: null`.
2. Read messages until matching id response; if a nested unexpected message
   arrives, protocol error and exit nonzero.
3. On result: parse `result.receipt` fields into real
   `grounded_kernel.receipts.CommandReceipt`:
   `argv=tuple(receipt["argv"])`, cwd, returncode, stdout, stderr, started_at,
   duration_ms, timed_out, stdin, sha256, prev_sha256. Append to the plugin's
   `receipts` list. Record in invocation `issued` list. Return the object.
4. On error response: raise `KernelError(error["message"])`.

Real plugins read only `.returncode`, `.stdout`, `.stderr` (and maybe pass
object through list); dataclass fidelity ensures identical behavior.

### 4.3 `ctx.respond` sidecar behavior (exact)

```python
class BridgeResponse:
    def __init__(self, verb_name, payload, receipts, budget): ...
```

- Returns a new `BridgeResponse` capturing `verb_name`, `payload` (must be
  dict; validated at return boundary), shallow copy of `receipts` list, and
  `budget` argument passed by plugin.
- Does not mutate/truncate payload, does not compute provenance/estimate.
- At invoke end, sidecar checks returned object is `BridgeResponse`; if not,
  returns `kind:"quarantined"` non-Response failure using Python
  `type(result).__name__`; if payload not dict returns non-object payload
  quarantine failure; else serializes payload and each receipt
  (`dataclasses`/`.to_dict()` if CommandReceipt; receipts must be
  CommandReceipt objects or JSON dicts) in `result`.
- Multiple `ctx.respond` calls are allowed; only the returned `BridgeResponse`
  is sent (matches Python: plugin return value is what PluginHandle checks).
  Side effects of earlier calls in oracle would have run `make_response`
  (mutating payload); plugins in scope call exactly once on return.

---

## 5. Rust bridge client implementation notes

- Module `phase2/core-rs/src/bridge.rs` (+ `plugins.rs`, `scenario.rs`):
  - Spawn lazily; store child, stdin (buffered line writer), stdout (BufReader
    line), stderr drain thread, next id counter, deadline timer, loaded handle
    cache/quarantine state.
  - Request loop: write request line, flush; loop `read_line`; enforce max
    frame; parse JSON; if it has `method == "host.exec"` and an `id`, handle
    callback synchronously against kernel/broker policy, write result/error
    line, continue; else must be response with matching `"id"`, return result
    or error.
  - No async runtime; std threads only. Use non-blocking/poll or reader thread
    with recv_timeout to enforce 120 s deadline (kill process group on timeout).
  - Receipt issuance: core's `run_command` returns sealed receipt; store in
    invocation `issued: Vec<CommandReceipt>`; on response validate receipt
    dict equality (all 11 fields, argv array; exact strings) against issued
    list; convert descriptor receipts to `CommandReceipt` preserving order;
    call core `make_response(verb_name, payload, receipts, kernel.dbs(),
    kernel.git_head, descriptor.budget)`. Note `Response` provenance/git_head
    are the kernel session snapshot, not recalculated after plugin git
    commands (oracle Kernel `_git_head` fixed at construction).
  - PluginOperation error mapping:
    - registry unknown plugin -> `KernelError(UnknownVerbError)` exact message
    - loaded verbs check unknown verb -> exact `UnknownVerbError`
    - sidecar quarantined -> set handle reason, return quarantine Response
    - transport/protocol failure -> quarantine reason
      `plugin host protocol error: <detail>`, return quarantine Response
  - `status`/`list_plugins` never touch bridge.
- `phase2/bridge/plugin_host.py` must be standalone stdlib + oracle package;
  no dependencies beyond `grounded-kernel/.venv`; invoked with `-u`; uses
  `json.dumps(..., ensure_ascii=True, separators=(",", ":"))` for wire lines
  (single-line guarantee) and `sys.stdout.write(line + "\n"); flush()`.
  Never print to stdout outside protocol.

---

## 6. Quarantine and error semantics summary

- Load-time contract failures are sticky per plugin handle for the session:
  `manifest`/`plugin_manifest` returns quarantined state; later
  `plugin_invoke` returns the quarantine refusal Response
  (`PARITY_CONTRACT.md` §10) without touching the bridge; listing shows
  `name — QUARANTINED (reason)` in `status`/`list_plugins`.
- Invocation exception or non-Response return quarantines the plugin; the
  failing call itself returns the quarantine refusal Response (oracle behavior:
  `PluginHandle.__getattr__` catch returns refusal Response, not raising).
- Bridge policy denial is raised inside the plugin as `KernelError`, so it
  normally quarantines the plugin with reason
  `"<plugin>.<verb> raised KernelError: host.exec denied: ..."` (unless plugin
  catches exceptions itself). This is an honest refusal, not fake output.
- Unknown plugin / unknown verb never quarantine; they raise
  `UnknownVerbError` (scenario error result).
- Protocol errors (malformed line, frame too big, wrong id, sidecar crash)
  quarantine the target plugin handle with `plugin host protocol error: ...`
  and return quarantine Response (for invoke) or error result (for manifest).
- Quarantine in Phase 2 is lifted only by a new session (dynamic
  re-registration is out of scope); no hidden retry.

---

## 7. Feasibility verification notes (real plugin code, d147e8f)

- `gitops.py`: read verbs call `ctx.run(["git", ...], receipts, cwd=str(Path(path).resolve()))`,
  then `ctx.respond(payload, receipts, budget=budget)`. Only ctx API used:
  `ctx.run`, `ctx.respond`. `git_commit` also uses `RepoRegistry(get_registry_path())`
  (reads `$GKH_REGISTRY_PATH` or `~/.gkh/registry.json`, isolated HOME) and
  `git add/diff/commit/log/status` through `ctx.run`; generic bridge supports
  it, but parity cases cover the three read verbs.
- `repomap.py`: `map_repo` uses `Path(path).expanduser().resolve()` (process
  cwd = workspace), pure Python filesystem scans (ignores hidden dirs and
  standard VCS/build dirs), `ctx.run` for three git commands, and
  `ctx.respond`. No `_kernel` access. `tomllib` is stdlib in Python 3.11+.
- `ci.py`: uses `Path(path).resolve() if path else Path(ctx._kernel._cwd).resolve()`,
  `RepoRegistry(get_registry_path())`, `ctx.run(["bash", "-c", cmd_str], receipts, cwd=str(p))`,
  writes log under `Path.home()/".gkh"/"logs"` (isolated HOME), parses
  stdout/stderr, returns `ctx.respond`. Requires fake kernel `_cwd`;
  no other kernel internals. `time.time()` epoch ms only affects log filename
  (normalized `<EPOCH_MS>`).
- None of the three plugins touch network, subprocess directly, or global
  mutable state beyond isolated filesystem reads/log write. All three import
  cleanly from the oracle venv with `PYTHONPATH=grounded-kernel/src`.

---

## 8. Bridge scenarios and tests

Scenario ops (`phase2/parity/CASES.md`): `plugin_manifest`,
`plugin_invoke`, `verb_list_plugins`, `verb_status` cover at-rest listing
token size, manifest parity, success/negative/budget truncation for gitops,
repomap, ci, and plugin output passing through core budget/provenance.

Non-parity Rust integration tests required (because they assert Phase 2's
stricter security policy or failure injection):

1. Policy denial for non-allowlisted executable (`sh`/`python3`) yields
   `exec_denied` and quarantines handle with honest reason.
2. cwd outside workspace (via plugin path argument or injected request) is
   denied; workspace symlink cwd escape canonicalizes outside and is denied.
3. env override denied; timeout >900 denied; invalid argv denied.
4. Sidecar crash/kill mid-invoke quarantines with
   `plugin host protocol error: ...`; subsequent invoke returns refusal
   Response with no restart; listing shows QUARANTINED.
5. Malformed frame / frame >16 MiB quarantine and kill.
6. `plugin_host.py` AST scan: no direct process-spawn APIs; no copies of
   plugin modules.
7. Bridge listing/manifest matches oracle for all 13 registry entries (and
   loads the three in-scope modules); unknown plugin/verb messages exact.
8. Context lifecycle: lazy spawn only on manifest/invoke; status/list_plugins
   and read/write/ledger ops never spawn; shutdown reaps process; no zombie.

---

## 9. Embedded CPython vs sidecar

Evaluation criteria and measurement expectations are in
`phase2/bridge/EVAL.md`. Phase 2 ships the sidecar; embedded CPython is a
future option if startup/state-sharing metrics justify it. The sidecar's
per-call JSON serialization is the main overhead; `EVAL.md` requires recording
cold start, warm invoke overhead, payload bytes, RSS, and failure behavior so
the decision is evidence-based.
