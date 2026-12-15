# GKH Phase 2 Parity Contract (`gkh-phase2/1.0`)

**Status:** Normative for Phase 2. Implementers build exactly against this file,
`phase2/schemas/*.schema.json`, `phase2/BRIDGE_PROTOCOL.md`,
`phase2/parity/CASES.md`, and `phase2/README.md`. The Python oracle is
`grounded-kernel/` at commit `d147e8fc9b4e7b81fe915636bb87f88753635bd8`
(`grounded-kernel/src/grounded_kernel/`). Where this contract and the running
Python oracle disagree on an in-scope API behavior, the oracle wins and this
contract must be corrected; do not silently diverge. Intentional Phase 2 gaps
and accepted deviations are enumerated in §12 and §13.

Normative schemas:

- `phase2/schemas/scenario.schema.json` — input scenario (`gkh-scenario/1.0`)
- `phase2/schemas/result.schema.json` — raw result (`gkh-result/1.0`)
- `phase2/schemas/plugin-bridge.schema.json` — sidecar wire message

---

## 1. Scope of the vertical slice

In scope (must be implemented in Rust and diffed against the oracle):

1. `receipts`: `CommandReceipt`, canonical seal, `run_command`, `parse_tool_json`.
2. `responses`: `Provenance`, `Response`, `make_response`, `enforce_budget`,
   exact `estimate`, `__str__`, `__repr__`.
3. `context_graph`: `ContextGraph` nodes/edges/threads, compile tiers, export,
   merge, SQLite archive, recall, inspect, rejected-subthread isolation.
   **Decision:** `MechanicalTaskLedger` is *not* in the Phase 2 slice (it is
   only consumed by the driver episode loop; declared gap G-01).
4. `ledger`: `_hash_receipt`, `_compute_entry_hash`, local-first JSONL journal,
   receipt store, >16,000-char digest form, hash-chain verify, tamper reasons.
5. `kernel` verb slice: `status`, `read`, `write`, `patch`, `edit`, `exec`,
   `search`, `audit_deliverables` (banned scan + test re-execution + claims),
   plus kernel wrappers `open_thread`, `close_thread`, `recall_thread`,
   `inspect_node`, `compile_context`, `list_plugins`, `ledger_append`,
   `ledger_verify`.
6. Python plugin boundary: sidecar protocol in `BRIDGE_PROTOCOL.md`, real
   `gitops` (`git_status`, `git_diff`, `git_log`), `repomap` (`map_repo`), and
   `ci` (`ci`) modules loaded from `grounded-kernel/src`, with all commands
   brokered through Rust core receipts and all plugin responses built by Rust
   core `make_response`.

Out of scope (declared gaps, §12): everything else in the Python package
(LLM/endpoints/driver/daemon/CLI formatting, compaction/CCR, the other ~57
verbs, dynamic plugin code execution, live magellan/atheneum services,
guards/signals, Windows).

Target platform: macOS/Linux POSIX (userland `sh`, `bash`, `git`, `grep`,
system `libsqlite3`). Rust edition 2021.

---

## 2. Canonical encodings and Python-compatible JSON

All Python behavior below depends on `json`'s exact formatting. Rust must not
substitute serde_json defaults.

### 2.1 Three encoders

Let `V` be any JSON value (`serde_json::Value`, with
`serde_json = { version = "=1.0.157", features = ["preserve_order"] }` so
object insertion order is preserved exactly as `json.loads` in Python does).

1. **`canonical(value)`** — byte-identical to
   `json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)`.
   Used for recept seals and ledger hashes.
   - Object keys sorted lexicographically by Unicode code point (Rust `str`
     UTF-8 byte order matches for valid UTF-8); no whitespace; `,` and `:`.
   - Strings: `"` → `\"`, `\` → `\\`, `\b \f \n \r \t` for controls 0x08 0x0c
     0x0a 0x0d 0x09, other code points `< 0x20` → `\u00xx` (lowercase hex),
     code points `0x20..=0x7e` literal, all code points `>= 0x7f` escaped as
     lowercase `\uxxxx`; astral code points as a UTF-16 surrogate pair
     (`\ud83d\ude00`). `/` is not escaped. This matches Python `ensure_ascii=True`.
   - UTF-8 bytes of the resulting ASCII string are hashed.
2. **`default_json(value)`** — byte-identical to
   `json.dumps(value, default=str)` (ensure_ascii defaults to `True`, default
   separators are `", "` and `": "`, insertion order, no indent). Used by
   `_estimate(payload) = default_json(payload).len() // 4` and by ledger
   `json.dumps(payload)` / `json.dumps(chain)` / `json.dumps(entry)` calls.
3. **`pretty_json(payload)`** — byte-identical to
   `json.dumps(payload, indent=2, default=str)` (ensure_ascii True, key order
   preserved, `",\n"` between items, `": "` after keys; empty `{}`/`[]` inline;
   no trailing newline). Used by `Response.__str__`.

Numbers: Phase 2 scenario/result fixtures use integers except `weight` (number,
default `1.0`), `share` (`round(...,4)` in `repomap`), and `duration_s` (parsed
from `ci` output). Rust must format finite floats like Python `repr(float)` for
the values exercised (`0.0`, `1.0`, `0.5`, `0.25`, `0.001`, `0.002`): `serde_json`
prints these identically. Floats requiring Python's exponent padding (e.g.
`1e-06`) are an explicit fixture restriction (G-09); unit tests must still pin
`1.0`/`0.0` vs integer `1`/`0` distinction (`1.0` must serialize as `1.0`).

Object key order is **semantically significant** wherever Python calls
`json.dumps(payload)` (context payload strings, ledger `payload_str` digest and
journal line bytes, `Response.__str__`). Both parsers must preserve source key
order: Python uses `json.loads` (dict insertion order); Rust must enable
serde_json `preserve_order` (indexmap is cached: `indexmap 2.15.0`). Construct
protocol objects in the exact insertion order shown in this document.

### 2.2 Timestamps

Python `datetime.now(timezone.utc).isoformat()` produces
`YYYY-MM-DDTHH:MM:SS.ffffff+00:00` (6-digit microseconds when non-zero; no
fraction when microsecond == 0). Rust format must be `+00:00` (not `Z`), with
the same omission rule. All timestamps are normalized in parity diffs (§8).

---

## 3. Session, temp workspace, fixture, and environment

Both `phase2/parity/oracle_runner.py` and `gkh-core-rs run-scenario` execute a
scenario in a **fresh dedicated isolated temp root**. They must produce the same
logical result without sharing files.

### 3.1 Directory layout

```
<TMP>/                     runner-created realpath temp dir (e.g. mkdtemp("gkh-phase2-"))
<TMP>/ws/                  workspace (default workspace_name="ws")
<TMP>/home/                isolated HOME
<TMP>/tmp/                 isolated TMPDIR
<TMP>/bin/                 prepended PATH (stub executables)
<TMP>/<atheneum_db_rel>    default missing_atheneum.db (non-existent unless fixture creates it)
```

- `<TMP>` in normalized results is the placeholder for both the raw path and
  its filesystem-resolved realpath (macOS `/var` vs `/private/var`).
- The scenario process changes its current working directory to `<TMP>/ws`
  before constructing the kernel and executing operations. The workspace path
  passed as `cwd` is the **resolved canonical absolute** `<TMP>/ws` (Python
  runner: `str(Path(ws).resolve())`; Rust: `fs::canonicalize`).
- Kernel construction is equivalent to Python:
  `connect(project_or_db=None, cwd=<workspace>, atheneum_db=<TMP>/<atheneum_db_rel>)`.
  `project = Path(cwd).name = workspace_name`; `session_id = GKH_SESSION_ID`
  (always set by runner) or `f"{project}-session"`; `_db = None`; `timeout = 60`;
  `gate_timeout = 900`. `_dbs()` returns exactly
  `{"atheneum": "<atheneum_db absolute path>"}` (no `magellan` key because
  `_db is None`). `atheneum_db` path is formed as `<TMP>/<atheneum_db_rel>` and
  not resolved if it does not exist.
- Kernel construction runs `run_command(["git", "rev-parse", "HEAD"], cwd, 10)`
  and sets `git_head = stdout.strip()` iff `returncode == 0`, else `None`. That
  receipt is **not** retained in any provenance. Git fixture setup must happen
  before this so `git_head` is populated.
- Process current directory remains `<TMP>/ws` for the whole scenario. This
  matters because real plugins call `Path(path).resolve()` relative to process
  cwd (not `Kernel._cwd`), and is kept identical for the sidecar host.

### 3.2 Session environment (exact)

Construct the environment passed to child commands (broker, audit, kernel
`_run`) and to the sidecar from **scrubbed** process env:

1. Start from the parent process environment.
2. Remove every variable starting with `GKH_`, `GIT_`, `PYTHON`, `ATHENEUM`,
   `MAGALLAN`; remove `VIRTUAL_ENV`, `CONDA_PREFIX`, `OLDPWD`.
3. Set:
   - `HOME=<TMP>/home`
   - `TMPDIR=<TMP>/tmp`
   - `PATH=<TMP>/bin:<inherited PATH after scrubbing>` (must include `sh`,
     `bash`, `git`, `grep`; stub `bin` entries shadow host tools)
   - `GIT_CEILING_DIRECTORIES=<TMP>` (prevents ambient parent repo discovery)
   - `GIT_CONFIG_NOSYSTEM=1`
   - `LC_ALL=C`, `LANG=C`, `TZ=UTC`, `COLUMNS=80`
   - `GKH_SESSION_ID=<session_id>`
   - `PYTHONDONTWRITEBYTECODE=1`, `PYTHONHASHSEED=0` (oracle runner and
     sidecar; harmless to child commands)
4. Create `<TMP>/home`, `<TMP>/tmp`, `<TMP>/bin`, `<TMP>/ws`.
5. The oracle runner sets this environment on its own process **before
   importing** `grounded_kernel` (or at least before `connect`; note module-level
   `DEFAULT_ATHENEUM_DB` reads `HOME` at import, but explicit `atheneum_db=` is
   always passed). The Rust binary applies it to all spawned commands and to the
   plugin sidecar; the Rust runner itself does not need to mutate its own env
   except for `run-scenario` fixture setup commands.
6. Sidecar-only extra env (not passed to brokered commands): prepend
   `grounded-kernel/src` to `PYTHONPATH` (absolute repo path). Brokered
   commands receive the session env exactly (no `PYTHONPATH` addition unless
   the scenario env override provides one, which is not used).

No network, no model calls, no access to real `$HOME`, no ambient git config.

### 3.3 Fixture setup (deterministic, declarative)

Fixture fields are defined in `scenario.schema.json`. Apply in this order:

1. Create dirs; write `workspace_files` (UTF-8, mode 0644, parent dirs created);
   `workspace_executables` (mode 0755); `workspace_binary_hex` decoded bytes;
   `workspace_dirs` (empty dirs).
2. Write `home_files` under `<TMP>/home` (0644, dirs created); `bin_files` under
   `<TMP>/bin` (0755); `temp_files` under `<TMP>` (0644, dirs created).
3. Create `symlinks` with the raw target string (`os.symlink` / Rust
   `std::os::unix::fs::symlink`), link path under workspace.
4. If `fixture.git` present and `init != false`:
   - Run in workspace with env = session env plus:
     `GIT_AUTHOR_NAME=user_name`, `GIT_AUTHOR_EMAIL=user_email`,
     `GIT_COMMITTER_NAME=user_name`, `GIT_COMMITTER_EMAIL=user_email`,
     `GIT_AUTHOR_DATE=author_date`, `GIT_COMMITTER_DATE=committer_date`.
   - `git init -b <branch>` (if branch flag unsupported, `git init` then
     `git checkout -b <branch>`; both sides on same host git), `git add -A`,
     `git commit -m <commit_message>` (author/committer dates fixed, so commit
     hash is deterministic across both runners on the same host; result
     `git_head` must match exactly).
   - No `.gitattributes` normalization surprises: fixtures use LF text.
   - Fixture setup commands are not receipted and are not part of results.
5. All fixture filesystem writes happen before operations. File mtimes are not
   part of any comparison. Scenario files must be authored with every JSON
   object's keys in the intended insertion order (do not post-sort them).

---

## 4. Scenario operations

An operation is `{"op": "...", "id": "<optional string|null>", "args": {...}}`
(flat args live inside `args`). Omitted args take the Python signature default.
Explicit `null` is passed as Python `None` where the schema allows it. Every op
is executed sequentially in one persistent kernel session/context graph. An
exception is captured into an error result and the scenario continues.

### 4.1 Result shape per operation

- **Response-returning ops** produce, on success:
  `{"id": <id or null>, "op": <op>, "status": "ok", "response": <Response.to_dict()>,
    "response_ok": <Response.ok>, "response_repr": <repr(Response)>,
    "response_str": <str(Response)>, "receipt_hash_validity": [<bool|null>...]}`.
  `response` is exactly `Response.to_dict()`:
  `verb, payload, token_estimate, estimate_method, budget, truncated, provenance`
  with `provenance = {commands, timestamp, dbs, git_head}` and
  `estimate_method = "len(json.dumps(payload)) // 4 — heuristic chars-to-tokens estimate"`.
  `receipt_hash_validity` has one entry per provenance receipt: `null` if
  `sha256 == ""`, otherwise boolean recomputed by the runner (raw result always
  carries real hashes; valid must be `true`).
- **Non-Response ops** produce `{"id", "op", "status":"ok", "value": <JSON>}`
  where `value` is the projection defined below (`null` is explicit).
- **Errors** produce
  `{"id", "op", "status":"error", "error_type": <Python class name>, "error_message": <str(exc)>}`.
  `error_type` is `KernelError`, `UnknownVerbError`, `ValueError`, `TypeError`,
  or (for Rust-originated decode faults that mirror Python call errors) the
  matching Python built-in name. Rust error enum must serialize this name.
  Deserialization/type errors in scenario args are harness errors, not per-op
  errors (exit 2).

Projections for ContextGraph raw returns (insertion order as written):

- `ContextNode`: `{node_id, kind, label, payload, thread_id, created_at}`
  (same as `inspect_node`/`export_subthread` node object).
- `Thread`: `{thread_id, title, status (string value), invariants, node_ids,
  summary, created_at, closed_at}`.
- `ContextEdge`: `{from_node, to_node, relation, weight}`.
- `None` -> `null`; strings/dicts returned directly.

Path resolution rules for scenario args:
- `archive_db` / `archive_db_path`: if string, resolve against workspace
  (`<workspace>/<rel>`; absolute accepted only if it is the workspace or a
  descendant? For parity scenarios all are relative). Pass the resulting
  absolute path to the API. If omitted/null, pass `None` to ContextGraph ops;
  for `verb_close_thread`/`verb_recall_thread`/`verb_inspect_node`, omitted/null
  uses the Kernel wrapper default `<workspace>/.gkh/archive.db`.
- `receipt_run.cwd`: omitted -> workspace; relative -> resolved against
  workspace; resulting canonical path must be inside workspace (scenario
  invariant).
- Plugin `path` args are passed verbatim to the plugin; plugin resolves against
  process cwd = workspace (see §7 / BRIDGE_PROTOCOL).

### 4.2 ContextGraph operations (direct API)

| op | args (defaults) | call / value |
| :--- | :--- | :--- |
| `context_set_root_invariants` | `invariants` | `graph.set_root_invariants(invariants)`; value `null` |
| `context_open_thread` | `thread_id`, `title`, `invariants?=[]` | `open_thread`; value Thread projection |
| `context_add_node` | `node_id`, `kind`, `label`, `payload?={}`, `thread_id?=null` | `add_node`; value ContextNode projection. Note `payload or {}` (empty dict stays `{}`); `thread_id or active_thread_id` (empty string is falsy → active); appends to thread only if `tid in self.threads` |
| `context_add_edge` | `from_node`, `to_node`, `relation`, `weight?=1.0` | `add_edge`; value ContextEdge projection; validates both endpoints exist (`Source node "..." does not exist` / `Target node "..." does not exist`) |
| `context_inspect_node` | `node_id`, `archive_db?=null` | `inspect_node(node_id, archive_db_path=<resolved or None>)`; value dict |
| `context_compile` | `max_tokens?=4096` | `compile_context(max_tokens=...)`; value string |
| `context_close_thread` | `thread_id`, `summary`, `archive_db?=null` | `close_thread(thread_id, summary, archive_db_path=<resolved or None>)`; value summary card string. Default `null` means **no archive** at API level |
| `context_recall_thread` | `thread_id`, `archive_db?=null` | `recall_thread`; value Thread projection |
| `context_export_subthread` | `thread_id` | `export_subthread`; value export dict |
| `context_merge_subthread` | `subthread`, `parent_thread_id?=null` | `merge_subthread`; value Thread projection |
| `context_archive_rejected` | `subthread`, `reason`, `archive_db?=null` | `archive_rejected_subthread`; value `null` |

### 4.3 Kernel verb operations (Response-returning)

| op | args (defaults) | call |
| :--- | :--- | :--- |
| `verb_status` | `budget?=400` | `k.status(budget=...)` |
| `verb_read` | `path`, `start?`, `end?`, `start_line?`, `end_line?`, `budget?=1200` | `k.read(...)` passing only supplied nullable args (supplied `null` = `None`). Note signature budget default is **1200** though `VERBS` usage text says 400 |
| `verb_write` | `path`, `content`, `overwrite?=true`, `budget?=400` | `k.write(...)` |
| `verb_patch` | `path`, `target`, `replacement`, `budget?=400` | `k.patch(...)` |
| `verb_edit` | `path`, `search?=""`, `replace?=""`, `target?=""`, `replacement?=""`, `budget?=400` | `k.edit(...)` with only named keys (no extra kwargs fallback) |
| `verb_exec` | `cmd` (string or array), `timeout?=30`, `budget?=400` | `k.exec(...)` |
| `verb_search` | `pattern`, `path?="."`, `include_tests?=false`, `context_lines?=0`, `budget?=1000` | `k.search(...)`; signature budget default **1000** |
| `verb_audit_deliverables` | `path`, `claims?=null`, `budget?=1200`, `scan_scope?="diff"` | `k.audit_deliverables(...)` |
| `verb_open_thread` | `thread_id`, `title`, `invariants?`, `budget?=400` | `k.open_thread(...)` |
| `verb_close_thread` | `thread_id`, `summary`, `archive_db_path?=null`, `budget?=400` | `k.close_thread(...)` |
| `verb_recall_thread` | `thread_id`, `archive_db_path?=null`, `budget?=400` | `k.recall_thread(...)` |
| `verb_inspect_node` | `node_id`, `archive_db_path?=null`, `budget?=400` | `k.inspect_node(...)` |
| `verb_compile_context` | `max_tokens?=4096`, `budget?=400` | `k.compile_context(...)` |
| `verb_list_plugins` | `budget?=400` | `k.list_plugins()` |
| `plugin_invoke` | `plugin`, `verb`, `args?={}`, `budget?=400` | `getattr(k.plugins.<plugin>, <verb>)(**args, budget=budget)`; response verb is `"<plugin>.<verb>"` |

### 4.4 Response/receipt utility operations

| op | args (defaults) | semantics / value |
| :--- | :--- | :--- |
| `response_make` | `verb`, `payload`, `budget`, `receipts?=[]`, `dbs?` omitted→session `_dbs()`, `git_head?` omitted→session `_git_head` | Convert each `receipts` entry (`receiptInput`) to `CommandReceipt` preserving supplied fields (no sealing), call `make_response(verb, payload, receipts, dbs, git_head, budget)`. Response result. Payload is mutated in place by truncation (same as oracle) |
| `provenance_create` | `timestamp`, `commands`, `dbs`, `git_head` | Convert each element of `commands` that is an object containing `argv,cwd,returncode,stdout,stderr,started_at,duration_ms` into `CommandReceipt`; pass any other element verbatim. Call `Provenance(commands, timestamp, dbs, git_head)`. Value `provenance.to_dict()`. Error results for invalid timestamp/commands |
| `receipt_seal` | `receipt`, `prev_sha256?=""` | Construct `CommandReceipt` from `receipt` (defaults for omitted optionals), then `r.seal(prev)`. Value `{"unsealed": r_before_seal.to_dict(), "sealed": sealed.to_dict(), "hash_valid": <recomputed>, "deterministic": <seal twice equal>, "prev_chain_changes_hash": <seal("").sha256 != sealed.sha256>}`. Input `receipt.sha256` is ignored by `seal()` (replaced) and appears in `unsealed` |
| `receipt_run` | `argv`, `cwd?=workspace`, `timeout?=30`, `input_text?` omitted/`null`→not piped, `env?` | Call `run_command(argv, cwd=<resolved absolute>, timeout, env=<args.env verbatim if supplied else None>, input_text)`. Value `{"receipt": r.to_dict(), "hash_sealed": bool(r.sha256), "hash_valid": <recomputed>}` (hash_valid false if unsealed OSError receipt). Missing executable → error result `KernelError` |

### 4.5 Plugin operations

| op | args (defaults) | semantics / value |
| :--- | :--- | :--- |
| `plugin_manifest` | `plugin` | Python runner: `handle = k.plugins.plugin(plugin)`; read `handle.verbs` (forces `_load`, may quarantine), then value `{"name": plugin, "registry_purpose": registry[plugin]["purpose"], "registry_verbs": registry[plugin]["verbs"], "manifest": handle.manifest, "verbs": handle.verbs, "loaded": handle.loaded, "quarantined": handle.quarantined, "quarantine_reason": handle.quarantine_reason, "repr": repr(handle)}`. Unknown plugin → error `UnknownVerbError` with exact message (§10). Rust obtains manifest/verbs/quarantine from sidecar `manifest` and merges with its embedded registry |
| `plugin_invoke` | `plugin`, `verb`, `args?={}`, `budget?=400` | Execute via plugin manager/bridge; response result with `verb = "<plugin>.<verb>"`; errors (unknown plugin/verb) are error results with exact §10 messages |

### 4.6 Ledger operations

| op | args (defaults) | semantics / value |
| :--- | :--- | :--- |
| `ledger_hash_receipt` | `receipt` (object) | `_hash_receipt(receipt_dict)` → hex string value. If `receipt["sha256"]` is truthy return it unchanged; else canonical SHA-256 of the dict exactly as supplied (no defaults filled) |
| `ledger_hash_entry` | `entry` (object) | `_compute_entry_hash(entry)` → hex string value; exclude keys `entry_hash`, `payload_full`, `receipts`; canonical SHA-256 |
| `ledger_append` | `session_id`, `kind`, `verdict?=null`, `payload`, `receipts?=[]`, `budget?=400` | `k.ledger_append(session_id, kind, verdict, payload, receipts=<list of dicts>, budget=...)`. Response result. Note Python accepts dicts in `receipts` and does not convert them |
| `ledger_verify` | `session_id`, `budget?=400` | `k.ledger_verify(session_id, budget=...)`; Response result |

---

## 5. Rust core module contracts

Crate layout/build commands are in `phase2/README.md`. Module behavior must be
a direct port of the named oracle functions; this section pins non-obvious
details, exact paths, SQL, hashes, and strings.

### 5.1 `receipts.rs`

Oracle: `src/grounded_kernel/receipts.py`.

- `CommandReceipt` fields and `to_dict()` key order:
  `argv` (array of strings; Python tuple serialized as list), `cwd`,
  `returncode`, `stdout`, `stderr`, `started_at`, `duration_ms`, `timed_out`,
  `stdin`, `sha256`, `prev_sha256`.
- `seal(prev_sha256="")`: body = all 11 fields above with `argv` list,
  `sha256=""`, `prev_sha256=prev` (param, not existing); hash =
  `SHA-256(canonical(body))` lowercase hex; returns receipt with that
  `sha256` and `prev_sha256=prev`.
- `run_command(argv, cwd, timeout, env=None, input_text=None)`:
  - Spawn argv directly, `cwd=cwd`, exact env if `Some` else inherited process
    env (Python `env=None` inherits; note Rust should inherit its own process
    env, which for oracle runner is the session env; for Rust `run-scenario`
    child commands are passed session env explicitly by kernel/broker).
  - New session/process group (`start_new_session=True`; Rust
    `CommandExt::process_group(0)` or `setsid`), stdout/stderr piped; stdin
    piped iff `input_text.is_some()`.
  - Decode bytes UTF-8 with replacement errors (`errors="replace"`); `None`→"".
  - `started_at` captured immediately before spawn via Python UTC isoformat;
    `duration_ms = int(monotonic_elapsed * 1000)`.
  - Normal completion: receipt with returncode, full raw stdout/stderr,
    `stdin=input_text.unwrap_or("")`, `timed_out=false`, **sealed with
    prev=""**. Non-zero exit is not an error.
  - Timeout: kill process group with `SIGKILL` (`libc::kill(-pid, SIGKILL)`),
    wait/collect partial output up to 1s; return receipt `returncode=-1`,
    `timed_out=true`, `stdout=<partial or "">`,
    `stderr=<partial> + "\n[grounded-kernel] TIMEOUT after {timeout}s; output above is partial."`,
    `stdin=input_text.unwrap_or("")`, sealed with prev="".
  - Missing executable (`FileNotFoundError` / `ENOENT` on spawn): raise
    `KernelError` with exact message:
    `required CLI not found on PATH: {cmd_name_python_repr} ({exc_python_like}). The kernel orchestrates real local CLIs; install it or fix PATH.`
    where `cmd_name = argv[0]` (or `""`), `cmd_name_python_repr` uses single
    quotes (`'foo'`); if `cmd_name` contains any of `| > ; & ' " ( )` append
    exactly:
    ` The command contains shell syntax (pipes/redirects/quotes) — k.exec does NOT run a shell. Either pass an argv array (['find', path, '-name', pattern]) or wrap in ['sh', '-c', 'your shell line'].`
    `exc_python_like` for ENOENT must be formatted Python-style
    (`[Errno 2] No such file or directory: '<filename>'`, where `<filename>` is
    argv[0] for missing binary or cwd if Python raises on cwd). Normalizer
    replaces the parenthesized `<exc>` with `(<OS_ERROR>)` (§8), so the
    teaching prefix/suffix and hint are what is byte-compared.
  - Other `OSError`: return **unsealed** receipt (`sha256=""`,
    `prev_sha256=""`) `returncode=-1`, stdout `""`, stderr
    `[grounded-kernel] OS ERROR: <exc>`, duration/started set, stdin recorded.
  - If interrupted/killed by other error, kill process group before unwinding.
- `parse_tool_json(stdout)`: scan chars left-to-right; at each `{` or `[`,
  try to decode the first JSON value starting there (tolerating trailing
  non-JSON); return first success, else `None`.
- `libc` usage: confine `unsafe` to process-group kill in `receipts.rs` /
  `bridge.rs` and SQLite FFI in `sqlite.rs`; no other unsafe blocks.
  `#![deny(unsafe_op_in_unsafe_fn)]`.

### 5.2 `responses.rs`

Oracle: `src/grounded_kernel/responses.py`.

- `ESTIMATE_METHOD` exact constant:
  `len(json.dumps(payload)) // 4 — heuristic chars-to-tokens estimate`
  (contains U+2014 em dash).
- `Provenance(commands, timestamp, dbs, git_head)` validates in order:
  - `timestamp` non-string or empty → `KernelError("Provenance requires a non-empty timestamp.")`
  - `commands` not list or any element not `CommandReceipt` →
    `KernelError("Provenance.commands must be a list of CommandReceipt objects; hand-written provenance is a kernel bug.")`
  - `to_dict()` key order: `commands`, `timestamp`, `dbs`, `git_head`.
- `Response`: fields `verb, payload, provenance, token_estimate, budget,
  truncated, estimate_method`. `ok = not bool(payload.get("error"))` using
  Python truthiness (missing/null/false/0/""/[]/{} are false). `to_dict()` key
  order: `verb, payload, token_estimate, estimate_method, budget, truncated,
  provenance`. `repr`:
  `<Response {verb}: ~{token_estimate} tok (budget {budget}){flag}, {len(commands)} receipts>`
  where `flag` is `" truncated"` if truncated else `""`. `__str__` =
  `pretty_json(payload)`. Slice indexing `resp[0:10]` = first 10 characters of
  `str(resp)` (used in `response_slice_10` in Phase 0; Phase 2 result schema
  only records `response_str`; unit tests should still test slicing).
- `_estimate(payload) = default_json(payload).chars_count() // 4` (ASCII output
  for non-ASCII escaped; Python `len` counts Unicode chars after escaping, all
  ASCII, so byte length equals char length).
- `_longest_list(node, best)`: pre-order DFS; if node is list and `best` unset
  or `len(node) > len(best)` update (strict `>` keeps first on ties); then
  recurse into list items in order; if dict, recurse into values in insertion
  order.
- `_longest_string_ref(node, best)`: dict: iterate entries insertion order; skip
  key `"truncation_note"`; if value is string and better (strict `>` by char
  length) set `(dict, key)`; else recurse into value. list: recurse items.
- `_shrink(payload, budget)`: loop up to 100_000:
  if estimate <= budget break; find longest list; if len > 1 pop last item,
  set truncated=true, continue; else find longest string (excluding note); if
  len > 80 replace with first `len // 2` chars (Python char slice; Rust
  `chars().take(n)`), set truncated=true, continue; else break.
- `enforce_budget(payload, budget)`: `t = _shrink(payload,budget)`; if `t`:
  set `payload["truncated"] = true` (insertion order at end in current map) and
  `payload["truncation_note"] = f"payload exceeded budget={budget} tokens ({ESTIMATE_METHOD}); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest."`;
  then `_shrink(payload,budget)` second pass; return `t` (from first pass; a
  payload only truncated in second pass still reports `false` but has marker).
  Marker is never removed; tiny budget may exceed floor.
- `make_response(verb, payload, receipts, dbs, git_head, budget)`: call
  `enforce_budget` mutating payload, create Provenance with timestamp now,
  token_estimate = `_estimate(payload)` after shrinking, truncated flag from
  enforce_budget.

### 5.3 `context_graph.rs` and `sqlite.rs`

Oracle: `src/grounded_kernel/context_graph.py`.

- `ThreadStatus` values `OPEN`, `RESOLVED`, `ARCHIVED`, `REJECTED`.
- `ContextNode` defaults: `payload={}`, `thread_id=None`, `created_at=now`.
  `estimated_tokens() = max(1, len(f"{kind}:{label} {default_json(payload)}") // 4)`.
  `to_l0_card()`: `f"[{kind}:{node_id}] {label}"` plus
  `f" [exit:{payload['exit_code']}]"` iff `"exit_code" in payload` (value
  serialized with Python str: ints plain; use JSON scalar formatting; `None` ->
  `None`, bool -> `True`/`False`).
- `Thread.to_summary_card()`:
  `[Thread:{thread_id} ({status.value})] {title} -> {summary or "No summary recorded."}`.
- `ContextGraph.__init__(session_id="default")`: empty nodes (insertion
  ordered map), edges vec, threads ordered map, `active_thread_id=None`,
  `root_invariants=[]`.
- `set_root_invariants(invariants)`: copy list.
- `add_node`: duplicate `node_id` → `ValueError('Node with id "{node_id}" already exists')`;
  `tid = thread_id or active_thread_id`; `payload = payload or {}`; insert
  node; if `tid` and `tid in threads` append node_id to thread's `node_ids`.
  Returns node.
- `inspect_node(node_id, archive_db_path=None)`: if in memory return dict key
  order `node_id, kind, label, payload, thread_id, created_at`; else if
  `archive_db_path` exists, query
  `SELECT node_id, thread_id, kind, label, payload, created_at FROM thread_nodes_archive WHERE node_id = ?`;
  if found parse payload JSON, cache in `self.nodes` with archived
  created_at/thread_id, return dict with key order `node_id, kind, label,
  payload, thread_id, created_at`; else raise
  `ValueError('Node "{node_id}" not found in memory or archive')`.
- `add_edge`: validate source/target existence in that order with errors
  `Source node "{from_node}" does not exist` /
  `Target node "{to_node}" does not exist`; append edge
  `{from_node,to_node,relation,weight}` default 1.0.
- `open_thread(thread_id, title, invariants=None)`: replace existing same-id
  thread; status OPEN; invariants copy `invariants or []`; created_at now;
  summary/closed_at None; set `active_thread_id = thread_id`; return thread.
- `close_thread(thread_id, summary, archive_db_path=None)`: unknown →
  `ValueError('Thread "{thread_id}" not found')`; set status ARCHIVED, summary,
  closed_at now; if `archive_db_path` truthy call `_archive_thread_to_sqlite`;
  if active_thread_id == thread_id set None; return summary card.
- `recall_thread(thread_id, archive_db_path=None)`: if in `self.threads` return
  it; else if archive path load from SQLite (cache into `self.threads` and
  nodes into `self.nodes` if absent); else raise
  `ValueError('Thread "{thread_id}" not found in memory or archive')`.
- `export_subthread(thread_id)`: unknown → `ValueError('Thread "{thread_id}" not found')`;
  returns dict key order:
  `thread_id, title, status, invariants, node_ids, summary, created_at, closed_at, nodes, edges`.
  `nodes`: for each nid in thread.node_ids (in order) if node exists, object
  key order `node_id, kind, label, payload, thread_id, created_at`.
  `edges`: original edge list order, only edges with both endpoints in
  `set(thread.node_ids)`; object key order `from_node, to_node, relation, weight`.
- `merge_subthread(subthread_data, parent_thread_id=None)`: `tid =
  subthread_data["thread_id"]`; status = `ThreadStatus(value)` if value in
  enum else `ThreadStatus.RESOLVED` (missing status defaults `"RESOLVED"`);
  title default `f"Subthread {tid}"`; invariants default `[]`; node_ids
  `list(data.get("node_ids", []))`; summary/closed_at `get`; created_at default
  now. Store thread in `self.threads[tid]` (replacing). For each node in
  `data.get("nodes", [])`: create node with defaults kind `"action"`, label
  `""`, payload `{}`, created_at default now (thread_id forced to `tid`),
  overwrite `self.nodes[nid]`. For edges: append only if both endpoints exist
  in `self.nodes`; defaults relation `"subtask_of"`, weight 1.0. Cross-link:
  `ptid = parent_thread_id or self.active_thread_id`; if `ptid in threads` and
  both child and parent have non-empty `node_ids`, let child_lead = last child
  node id, parent_lead = last parent node id; if both in `self.nodes`, append
  edge from child_lead to parent_lead relation `"subtask_of"` weight 1.0.
  Return merged thread.
- `archive_rejected_subthread(subthread_data, reason, archive_db_path=None)`:
  build Thread with status REJECTED, summary `"REJECTED: {reason}"`,
  closed_at now, invariants/node_ids/created_at from data (created_at default
  now); if archive path: insert all data nodes into `self.nodes` (overwriting,
  defaults kind action/label ""/payload {}/created_at default now, thread_id
  tid), archive thread to SQLite, then remove each data node id from
  `self.nodes`; never add thread to `self.threads`.
- `compile_context(max_tokens=4096)`: exact string:
  ```
  [TIER 0: ROOT INVARIANTS]
  - <inv>...
  <blank line>
  [TIER 1: ACTIVE THREAD & MIND-MAP]
  Active Thread: <title> (<thread_id>)
    - Invariant: <inv>...        # if active thread exists
  # else: "No active thread."
    <summary card>               # for each thread in insertion order where tid != active_thread_id and status in (ARCHIVED, RESOLVED), prefix two spaces
  <blank line>
  [TIER 2: WORKING SET & OBSERVATIONS]
  • [<kind>:<node_id>] <label>    # full L2 mode
    Payload: <default_json(payload)>   # only if payload non-empty
  # or L0 mode: "• " + to_l0_card()
  ```
  Tier 2 node selection: if active thread exists, `[nodes[nid] for nid in
  active_thread.node_ids if nid in nodes]` in thread node_ids order (including
  duplicates if any); else all nodes in insertion order. Budget:
  `tier0_text = join(tier0_lines, "\n")`, `tier1_text` same;
  `used_so_far = (len_chars(tier0_text)+len_chars(tier1_text)) // 4`;
  `tier2_budget = max(100, max_tokens - used_so_far - 200)`;
  `current_tier2_size = sum(n.estimated_tokens())`; if `<= tier2_budget` L2
  else L0 for all active nodes. Final join `[tier0_text, tier1_text,
  join(tier2_lines,"\n")]` with `"\n\n"`. Note Tier 3 is only the `-200`
  headroom subtraction; after closing active thread, compile uses all
  in-memory nodes including archived ones. Use `default_json` for payload
  strings (spaces, ensure_ascii).
- SQLite archive path/file:
  - Kernel wrapper default path `<cwd>/.gkh/archive.db`; `_archive_db(override)`
    returns override as-is if truthy else that path.
  - Create parent dirs (`mkdir -p`).
  - Exact DDL (names/columns/order must match; SQLite stores them):
    ```sql
    CREATE TABLE IF NOT EXISTS threads_archive (
        thread_id TEXT PRIMARY KEY,
        session_id TEXT,
        title TEXT,
        status TEXT,
        summary TEXT,
        invariants TEXT,
        node_ids TEXT,
        created_at TEXT,
        closed_at TEXT
    )
    ```
    ```sql
    CREATE TABLE IF NOT EXISTS thread_nodes_archive (
        node_id TEXT PRIMARY KEY,
        thread_id TEXT,
        kind TEXT,
        label TEXT,
        payload TEXT,
        created_at TEXT
    )
    ```
  - `INSERT OR REPLACE INTO threads_archive (thread_id, session_id, title, status, summary, invariants, node_ids, created_at, closed_at) VALUES (?,?,?,?,?,?,?,?,?)`
    with `session_id = self.session_id`, `invariants = default_json(thread.invariants)`,
    `node_ids = default_json(thread.node_ids)`, status enum value.
  - For each nid in thread.node_ids: if node in memory,
    `INSERT OR REPLACE INTO thread_nodes_archive (node_id, thread_id, kind, label, payload, created_at) VALUES (?,?,?,?,?,?)`
    with `payload = default_json(node.payload)`.
  - `_load_thread_from_sqlite`: if file absent return None; on
    `OperationalError`/`DatabaseError` (missing table etc) return None; query
    `SELECT thread_id, title, status, summary, invariants, node_ids, created_at, closed_at FROM threads_archive WHERE thread_id = ?`;
    parse JSON columns; load nodes with
    `SELECT node_id, kind, label, payload, created_at FROM thread_nodes_archive WHERE thread_id = ?`
    inserting only if `nid` not already in memory; construct Thread with parsed
    invariants/node_ids and enum status (invalid status raises ValueError? In
    Python `ThreadStatus(status)` inside try catches only sqlite errors ->
    ValueError propagates; archive writer only writes valid).
  - Rust SQLite FFI: `#[link(name = "sqlite3")] extern "C"`; use
    `sqlite3_open_v2` (READWRITE|CREATE, default journal), prepared statements,
    `sqlite3_bind_text` with `SQLITE_TRANSIENT` (`-1` destructor transmute),
    `sqlite3_step`, `sqlite3_column_text` → UTF-8 lossy/C string, finalize,
    errmsg. Do not shell out to `sqlite3` CLI. Same system SQLite used by both
    languages on a host; physical DB bytes/page layout are **not** compared
    (logical rows only).
  - SQLite text affinity: Python binds Python `str` as TEXT; Rust must bind
    exact strings as TEXT; NULL only where Python passes None (not used in
    archive writes).

### 5.4 `ledger.rs`

Oracle: `src/grounded_kernel/ledger.py`.

- `LedgerJournalCorrupt` exception; message
  `local journal is corrupt: {journal_path}: {exc}`.
- `_hash_receipt(receipt)`:
  - `CommandReceipt`: if `sha256` nonempty return it; else use `to_dict()`.
  - dict: if `receipt.get("sha256")` truthy return `str(sha256)`; else use dict
    as-is (no defaults, no key sorting in value; canonical sorts keys).
  - result `SHA-256(canonical(d))` hex.
- `_compute_entry_hash(entry)`: copy dict excluding keys `entry_hash`,
  `payload_full`, `receipts`; `SHA-256(canonical(copy))`.
- Paths under workspace:
  - journal dir `<cwd>/.gkh/ledger`, journal file
    `<dir>/{session_id}.jsonl`; receipt store `<dir>/receipts/{sha}.json`.
  - `_fetch_chain(kernel, session_id)`:
    - If journal file exists: read UTF-8 lines; for each nonblank line parse
      JSON object; remove key `payload_full`; append. Any read/parse error →
      `LedgerJournalCorrupt(f"local journal is corrupt: {path}: {exc}")`.
      Returns `(chain, None)`.
    - Else if `atheneum_db` does not exist: `([], None)`.
    - Else (Phase 2 implements call shape): invoke
      `["atheneum", "memory-get", str(atheneum_db), f"ledger_{session_id}", "--scope", "session"]`
      through kernel `_run` (receipt appended); if returncode != 0 → `([], receipt)`;
      parse `parse_tool_json(stdout)`; if falsy → `([], receipt)`;
      `content = parsed["items"][0]["data"]["content"]` if items;
      if content empty → `([], receipt)`; parse JSON; if list → `(chain, receipt)`;
      JSON error → `([], receipt)`; otherwise `([], receipt)`. (Live atheneum
      service is out of scope; absent-DB local-first behavior is required and
      tested.)
- `ledger_append(kernel, session_id, kind, verdict, payload, receipts, budget=400)`:
  1. `chain, fetch_receipt = _fetch_chain`; `out_receipts` starts with
     `[fetch_receipt]` if present.
  2. If chain empty: `seq=0`, `prev_hash="0"*64`; else
     `seq=last["sequence"]+1`, `prev_hash=last["entry_hash"]`.
  3. Convert receipts: if `CommandReceipt` -> `to_dict()`, else keep dict as
     provided. `receipt_hashes = [_hash_receipt(r) for r in receipt_dicts]`.
  4. `entry` dict inserted in this exact order: `session_id, sequence,
     timestamp (now UTC iso), kind, verdict, payload, receipt_hashes,
     prev_hash`.
  5. mkdir journal dir and receipts dir (parents). For each `(r_dict,r_hash)`:
     if `<receipts_dir>/<r_hash>.json` does not exist, write
     `default_json(r_dict)` UTF-8 (no trailing newline).
  6. `full_payload = entry["payload"]`; `payload_str = default_json(full_payload)`;
     if `len_chars(payload_str) > 16_000` replace `entry["payload"]` with dict
     in order `{"_digest": sha256_hex(payload_str.encode("utf-8")), "_bytes": len_chars(payload_str), "_journal": journal_path_string}`.
     (Payload characters are ASCII because `default_json` ensure_ascii=True, so
     char len == byte len.)
  7. `entry["entry_hash"] = _compute_entry_hash(entry)` (computed over stored
     digested form).
  8. Append `entry` to local `chain` var; append one journal line to journal
     file (open append/create UTF-8):
     `default_json({**entry, "payload_full": full_payload, "receipts": receipt_dicts}) + "\n"`
     — key order is entry's keys then `payload_full`, `receipts`; no sort_keys.
  9. If `atheneum_db` exists: `store_receipt = kernel._run(["atheneum",
     "memory-store", str(atheneum_db), f"ledger_{session_id}",
     default_json(chain), "--scope", "session"], out_receipts)`; parse
     `parse_tool_json(store_receipt.stdout)`; if None or returncode != 0 return
     make_response("ledger_append", `{"available": true, "error": "atheneum CLI failed to store ledger", "returncode": store_receipt.returncode, "stderr_tail": store_receipt.stderr[-300:] if len>300 else stderr}`, out_receipts, dbs, git_head, budget).
     Else return success payload `{"available": true, "session_id": session_id, "appended": true, "sequence": seq, "entry_hash": entry["entry_hash"]}`.
     If `atheneum_db` does not exist: return make_response("ledger_append",
     `{"available": false, "reason": f"no atheneum DB at {atheneum_db}; ledger is unavailable."}`,
     out_receipts, ...). **Note local journal is written before this check**
     (local-first quirk must be preserved).
- `ledger_verify(kernel, session_id, budget=400)`:
  - catch `LedgerJournalCorrupt` → Response payload
    `{"available": true, "session_id": session_id, "verdict": "FAIL", "reason": str(exc)}`
    with empty receipts.
  - `_fetch_chain`; if chain empty and `atheneum_db` absent → Response payload
    `{"available": false, "reason": f"no atheneum DB at {atheneum_db}; ledger verify is unavailable."}`
    (no `session_id`/`verdict`).
  - if fetch receipt, append to out_receipts; if receipt returncode !=0 and
    `"not found"` not in stderr.lower() → payload `{"available": true, "error": "atheneum CLI failed to fetch ledger", "stderr_tail": last300}`.
  - if chain empty → payload `{"available": true, "session_id": session_id,
    "verdict": "INCONCLUSIVE", "reason": "unknown or empty session chain"}`.
  - verify loop with expected_prev `"0"*64`, expected_seq 0:
    * sequence mismatch → FAIL reason
      `sequence gap detected at index {i}: expected {expected_seq}, got {entry.sequence}`
    * prev_hash mismatch → FAIL reason
      `broken prev_hash linkage at index {i} (seq {entry.sequence})`
    * recomputed `_compute_entry_hash(entry) != entry.entry_hash` → FAIL reason
      `hash mismatch at index {i} (seq {entry.sequence}): tampered data`
    * OK updates expected_prev=computed, expected_seq+=1.
  - PASS payload `{"available": true, "session_id": session_id, "verdict": "PASS", "reason": "chain verified successfully", "entries": len(chain)}`.
  - All responses verb `ledger_verify`, receipts out_receipts, dbs/git_head
    from kernel, budget.

### 5.5 `kernel.rs` verb semantics

Oracle: `src/grounded_kernel/kernel.py`, `src/grounded_kernel/audit.py`.
Port the functions directly; key observables and traps:

- `VERB_NAMES` = exact ordered `list(VERBS.keys())` from kernel.py (65 names):
  `read, edit, write, patch, exec, build_tool, status, context, investigate,
  search, impact, navigate, serve, guided_serve, math, review_changes, verify,
  recall, recall_lineage, mistakes, recall_tasks, recall_wiki, recall_recent,
  recall_fact, rerun, audit_deliverables, audit_security, audit_wiring,
  ledger_append, ledger_verify, learn_skill, verify_skill, list_skills,
  get_skill, run_skill, audit_pair, map_repo, adversarial_review, record_review,
  record_cheat, digest_failures, propose_edits, recall_rules, rule_outcome,
  settle_interventions, spawn, open_thread, close_thread, recall_thread,
  inspect_node, compile_context, list_plugins, register_plugin,
  register_plugin_code, load_persisted_plugins, evolve_skill, evolve_plugin,
  compose_plugin, dream, scaffold, git_status, git_diff, git_log, git_commit,
  ci`.
  `status.verbs_available` is this exact list.
- Plugin at-rest registry embedded in Rust (`plugins.rs`) must contain exactly
  these 13 names/purposes/verbs (sorted listing strings):
  - atheneum — `atheneum memory graph: decision threads, task kanban, session digests` — verbs `thread, tasks, task_done, digest`
  - ci — `ci gate runner with compact digest and failure signatures` — `ci`
  - context_manage — `model-callable context management: inspect and manage context segment policy & state` — `context_inspect, context_manage`
  - envoy — `envoy coordination bus: messages, heartbeat, agent presence` — `send_message, messages, heartbeat, agents`
  - gitops — `gitops receipted repository inspection and guarded mutations` — `git_status, git_diff, git_log, git_commit`
  - llmgrep — `llmgrep structural & semantic search: symbol references, facts, concepts` — `search`
  - magellan — `magellan code index: compiler-grade symbol graph, ICFG callers/callees, blast radius` — `find, refs, navigate, impact`
  - memoria — `memoria certified bridge: exact arithmetic, cortex-gated memory, floor-gated recall` — `calc, memorize, recollect, solve, check_invariants`
  - mirage — `mirage control flow graph: paths, dominance, loops, hotspots, blast zones` — `cfg, paths, hotspots, cycles`
  - repomap — `repomap codebase onboarding: detect languages, manifests, build/test layout, and verify command` — `map_repo, discover_calibration_pairs`
  - scaffold — `scaffold new codebase with manifest, git init, fail-first test, and registry entry` — `scaffold`
  - splice — `splice span-safe refactoring: graph-backed patching, rename, code suggestions` — `patch`
  - web — `web online research: search HTML endpoint, fetch and extract readable page text` — `search, fetch`
  Verb usage strings inside the registry are the exact `VERBS` dict values in
  `plugins/__init__.py:99-158` (needed for `plugin_manifest.registry_verbs` and
  unknown-plugin/verb messages). Listing value per name:
  `f"{name} — {purpose}"`; quarantined:
  `f"{name} — QUARANTINED ({quarantine_reason})"`; sorted by name.
- `status(budget=400)`: no receipts; payload key order:
  `project, cwd, git_head, database, atheneum_database, verbs_available, plugins`.
  `database` is `null` (standalone kernel); `atheneum_database` is absolute
  atheneum path string; `plugins` = `listing()` dict sorted. `make_response`
  with dbs/git_head.
- `read(path, start=None, end=None, budget=1200, start_line=None, end_line=None)`:
  - If `start_line is not None` and `start is not None`:
    `TypeError("k.read() got both 'start' and 'start_line' — pass only one")`;
    same for end/end_line.
  - `start = 1 if start is None else start`; `target = cwd/path` or absolute
    path verbatim; `norm_key = str(path)`; `s = max(1, start)`;
    `e = int(end) if end is not None else None`; cache key `(norm_key, s, e)`.
  - `_spec_exempt` = `"conductor"` in Path(norm_key).parts or basename in
    `("spec.md","plan.md")`.
  - `bucket_start = (s // 50) * 50`;
    `bucket_end = (((e or 1000) + 49) // 50) * 50`;
    `span_bucket = f"{norm_key}:{bucket_start}-{bucket_end}"`;
    increment `_read_counts[span_bucket]`.
  - If `not _spec_exempt and count >= 3`: payload key order
    `available:false, reason:"already read {cnt} times this generation — use the content you have (turn {first_t})", refusal:true, warning:"HARNESS_READ_SATURATION_LIMIT", path:norm_key, lines:[s,e], read_count:cnt, first_read_turn:first_t, excerpt_head:<file first 400 chars read_text utf-8 errors=replace or "">, guidance:"You have inspected {norm_key} lines {s}-{e} {cnt} times. Construct and apply your fix directly with k.patch('{norm_key}', target=..., replacement=...)."`
    with empty receipts and make_response (budget). `first_t` from
    `_read_first_turn.get(span_bucket, 1)` (set on first non-saturated call to
    `getattr(self,"_current_turn",1)` = 1).
  - Set `_read_first_turn.setdefault(span_bucket, 1)`.
  - Hot cache check before existence check: key `(norm_key, s, e)`; on hit
    move_to_end, copy payload, set `cached=true, available=true,
    refusal=false` (does not change found/start/end), make_response empty
    receipts. Cache is `OrderedDict` max 8 entries; store payload copy after
    successful read; insertion order/LRU eviction `popitem(last=False)`.
  - If not target.is_file(): payload key order `path:str(path), found:false,
    error:f"file not found: {path}"` (no available/refusal keys).
  - Read text `splitlines()` (Python semantics: removes line endings; trailing
    newline does not create extra line; supports \n/\r\n/\r and Unicode line
    separators per Python `str.splitlines`; fixtures use LF). OSError payload
    `{path, found:false, error:f"cannot read {path}: {err}"}`.
  - total_lines; `s=max(1,start)`; `e=min(total_lines,end) if end is not None
    else total_lines`; recompute cache key with clamped s,e; hot cache check
    again (same behavior). `selected_lines = lines[s-1:e]`; content numbered
    `"\n".join(f"{i+s}: {ln}")`. Receipt **unsealed** duration_ms=1:
    `argv=["read", str(path), f"--lines={s}-{e}"], returncode=0,
    stdout=f"read {len(selected)} lines ({s}-{e}) from {path}", stderr="",
    stdin="", sha256="", prev_sha256=""`.
  - Payload key order: `path, found:true, available:true, refusal:false,
    start_line:s, end_line:e, total_lines, content:content_numbered`.
  - Store payload copy in hot cache (LRU cap 8); make_response.
- `_resolve_write_target(path)`: `target = cwd/path` or absolute path;
  `workspace_root = cwd.resolve()`; `resolved = target.resolve(strict=False)`
  (follows existing symlinks and `..`); allowed iff `resolved == workspace_root`
  or `workspace_root` in resolved.parents. Returns original `target` (not
  resolved) if allowed else None.
- `write(path, content, overwrite=True, budget=400)`:
  - refused target None → payload `{path, written:false, error:"refused: '{path}' resolves outside the workspace ({cwd}). write() only creates/modifies files inside the current workspace."}`
  - exists and not overwrite → `{path, written:false, error:"file exists and overwrite=False: {path}"}`
  - mkdir parents; write UTF-8 (truncate); invalidate hot cache entries whose
    key[0] == str(path) or == target.name; on OSError payload error
    `cannot write {path}: {err}`.
  - Reset `_read_counts` keys starting with str(path) or target.name to 0;
    invalidate hot cache again.
  - Receipt unsealed duration_ms=1:
    `argv=["write", str(path), f"--bytes={num_bytes}", f"--lines={num_lines}"],
    stdout=f"wrote {num_bytes} bytes ({num_lines} lines) to {path}"` where
    `num_lines = len(content.splitlines())`, `num_bytes =
    len(content.encode("utf-8"))`.
  - payload `{path, written:true, bytes:num_bytes, lines:num_lines}`.
- `patch(path, target, replacement, budget=400)`:
  - placeholder check first: `str(path).strip().lower()` in
    `{path,file,file_path,target,filename,<path>,<file>}` → payload error
    `[HARNESS INTERVENTION] '{path}' is a placeholder variable name. Please substitute the real file path you intend to edit (e.g. 'src/module.py').`
  - empty `str(target).strip()` → payload error exact:
    `refused: target is empty. patch() replaces an exact, non-empty substring - it cannot mean 'prepend' or 'append'. To add content at the top of a file, k.read() it first and use its first real line as the target with your addition included in replacement, or use k.write() to rewrite the whole file.`
  - containment None → error
    `refused: '{path}' resolves outside the workspace ({cwd}). patch() only modifies files inside the current workspace.`
  - not file → `file not found: {path}`; read errors
    `cannot read {path}: {err}`.
  - exact substring search; if absent hint: take stripped non-empty lines of
    target, first_line = first; scan `text.splitlines()` for first line where
    `first_line in line`; `found_span = f"line {idx+1}: {line.strip()}"`; error
    `target string not found in {path}. Did you mean near {found_span}?` or
    without hint `target string not found in {path}.`.
  - `occurrences = text.count(target)` (non-overlapping count); replace first
    occurrence only; write; on OSError `cannot write patch to {path}: {err}`.
  - reset read counts/invalidate hot cache like write.
  - Receipt unsealed duration 1: `argv=["patch", str(path)]`, stdout
    `patched 1 occurrence in {path}`. Payload `{path, patched:true,
    occurrences_found: occurrences}`.
- `edit(path, search="", replace="", target="", replacement="", budget=400)`:
  - `search_str = search or target`; `replace_str = replace if replace != ""
    else replacement` (empty strings are falsy; no kwargs in Phase 2 op).
  - if not `str(search_str).strip()` → payload error
    `refused: search string is empty. edit() requires non-empty search text.`
  - containment None OR not file → payload error `file not found: {path}`
    (note edit collapses escape and missing into file not found); read OSError
    `cannot read {path}: {err}`.
  - exact match if `search_str in text`; else whitespace-normalized:
    `file_lines = text.splitlines(keepends=True)`;
    `search_lines = [l.strip() for l in search_str.splitlines() if l.strip()]`;
    if non-empty, slide windows comparing stripped file lines to search_lines;
    first match sets `matched_span = "".join(file_lines[i:i+n])`; if search_str
    does not end with `"\n"` and matched_span ends with `"\n"` and replace_str
    does not end with `"\n"`, append `"\n"` to replace_str.
  - no match hint: first_line = first line of search_str stripped; scan
    `text.splitlines()` (enumerate start=1) where `first_line in line or
    line.strip() in first_line`; hint ` Found near line {idx}: {line.strip()}.`
    else `""`; error
    `target string not found in {path}.{hint} Use k.read('{path}') to inspect lines.`
  - replace first occurrence of matched_span with replace_str; write; OSError
    `cannot write edit to {path}: {err}`; reset counts/cache.
  - Receipt unsealed duration 1: `argv=["edit", str(path)]`, stdout
    `edited 1 occurrence in {path}`; payload `{path, patched:true,
    occurrences_found:1}`.
- `exec(cmd, timeout=30, budget=400)`:
  - `argv = ["bash","-c",cmd]` if string else array as-is; receipt via
    `_run(argv, receipts, timeout=timeout)` (cwd workspace, session env). No
    exception for nonzero exit.
  - `_tail(text, limit=2000)`: if len_chars <= limit unchanged, cut false;
    else `f"[...{len_chars - limit} chars elided...]\n" + last limit chars`,
    cut true.
  - payload key order: `command` (string cmd if string else `" ".join(cmd)`),
    `returncode`, `timed_out`, `stdout` (tail), `stderr` (tail). No `error` on
    nonzero exit. Sealed subprocess receipt (duration/hash normalized).
- `search(pattern, path=".", include_tests=False, context_lines=0, budget=1000)`:
  - `search_key = f"{pattern}::{path}"`; increment `_search_counts`; if >=3
    return early make_response empty receipts payload key order:
    `warning:"HARNESS_SEARCH_SATURATION_LIMIT", pattern, path,
    inspections:count, guidance:"You have searched pattern {repr(pattern)} {count} times and have located the target symbols. Further searches of this pattern are blocked. Proceed directly to applying your fix with k.patch(path, target=..., replacement=...) or verifying with k.exec()."`
    (`repr(pattern)` Python single-quoted string repr). Note no `found`.
  - `search_target = path or "."`; exact argv order:
    `["grep","-rnI","-E","--exclude-dir=.git","--exclude-dir=.venv","--exclude-dir=venv","--exclude-dir=target","--exclude-dir=node_modules","--exclude-dir=__pycache__","--exclude-dir=.pytest_cache","--exclude-dir=.magellan","--include=*.py","--include=*.rs","--include=*.toml","--include=*.md","--include=*.json","--include=*.yaml","--include=*.yml","--include=*.sh"]`;
    if `search_target == "." and not include_tests` append `"--exclude-dir=tests"`;
    if `context_lines > 0` append `"-C", str(context_lines)`;
    append `"-m","50","--",pattern,search_target`.
  - `_run` receipt (sealed; grep rc 1 on no match is still a receipt, not
    error); `lines = [ln for ln in receipt.stdout.splitlines() if ln.strip()][:50]`;
    payload key order `pattern, found: bool(lines), match_count: len(lines), matches: lines`;
    if not lines append `guidance: "no matches in the repo. If the question asks about this feature, the honest answer is UNKNOWN."`.
- Kernel thread wrappers:
  - `open_thread(thread_id,title,invariants=None,budget=400)`: payload
    `{thread_id,title,status,invariants}`, empty receipts, verb `open_thread`.
  - `close_thread(thread_id,summary,archive_db_path=None,budget=400)`:
    `db_path = archive_db_path or <cwd>/.gkh/archive.db`; call graph close;
    payload `{thread_id, status:"ARCHIVED", summary_card, archived_to: db_path}`
    (db_path as string; scenario resolves relative input to absolute); empty
    receipts.
  - `recall_thread(thread_id,archive_db_path=None,budget=400)`:
    `db_path = archive_db_path or <cwd>/.gkh/archive.db`; try graph recall:
    payload `{available:true, thread_id, title, status, summary,
    node_count: len(node_ids), invariants}`; except Exception →
    `{available:false, thread_id, reason: str(ex)}`. Empty receipts; verb
    `recall_thread`. (Does not emit events in Phase 2 parity output.)
  - `inspect_node(node_id,archive_db_path=None,budget=400)`:
    `db_path=...default`; call graph.inspect_node; exceptions propagate as
    scenario error (ValueError). Payload is node dict.
  - `compile_context(max_tokens=4096,budget=400)`: payload key order
    `compiled_context, max_tokens, estimated_tokens: len_chars(compiled_context)//4,
    active_thread: graph.active_thread_id`. Empty receipts.
  - `list_plugins(budget=400)`: payload `{"plugins": listing(), "count": len(listing)}`
    key order plugins,count; empty receipts; verb `list_plugins`.
- `audit_deliverables(path, claims=None, budget=1200, scan_scope="diff")`:
  Port `audit.py` exactly, including:
  - Validation errors:
    `invalid scan_scope: {repr(scan_scope)}; must be 'diff' or 'repo'` (Python
    `repr` single-quoted);
    `audit target is not a directory: {root}` where
    `root = Path(path).expanduser().resolve()` absolute;
    claims validation (if exercised):
    `claims[{i}] must be a dict with string keys 'command' and 'expected_substring'; got {repr(claim)}`.
  - `MARKER_PATTERNS` in order: `todo!`, `unimplemented!`, `fixme`, `FIXME`,
    `TODO`, `HACK`, `XXX`, `for now`, `placeholder`, `temporary` — substring
    match on raw line in that order, one hit per matching marker (a line can
    produce multiple hits), snippet = stripped line first 160 chars. Auditor
    module exemption: if file basename in `{audit.py, detectors.py,
    audit_security.py}` and stripped line matches
    `^(?:[rRfFbBuU]{1,2})?(?:'''|"""|'|")` prefix, skip all marker hits for
    that line (the regex on the *stripped* line).
  - Source detection: if `<root>/src` is a directory and
    `sorted(root.glob("src/**/*.rs"))` nonempty → language `rust`, files those;
    else Python: sorted rglob `*.py` excluding any relative path part starting
    with `.` or equal `target`; if none → language `none`, no files.
  - Rust extra patterns per line: `#[allow(` without `reason\s*=` → pattern
    `"#[allow( without reason ="`; `return\s+(?:true|false|Ok\((?:\(\)|0|"")\))\s*;`
    without `#[cfg(test)` on same line → `"hardcoded stub return"`.
  - `scan_scope=="diff"`: `_git_changed_files` runs via `run_command` (sealed
    receipts appended): `git rev-parse --is-inside-work-tree` (cwd root,
    timeout 30; KernelError on missing git → treat as non-git None); if
    returncode==0 and stdout.strip()=="true": `git diff --name-only HEAD`
    (if nonzero fallback `git diff --name-only --cached`), and
    `git ls-files --others --exclude-standard`; union existing regular files
    under root, sorted; `None` if not git. Filter changed files by language
    rules (`rust`: `.rs` under `<root>/src`; `python`: `.py` not in dot/target
    path parts and under root). If no files (including changed empty while
    source exists) → scan PASS `files_scanned:0`, note
    `"no changed files — nothing to scan"`, policy_source
    `"AGENTS.md pre-commit scan (verbatim pattern set)"`. Non-git → scan all
    discovered source files (diff scope behaves as repo scope).
  - `scan_scope=="repo"` scans all discovered files. No files → scan status
    `INCONCLUSIVE`, language `none`, files_scanned 0, note
    `"no Rust (src/**/*.rs) or Python (**/*.py) source files found; the banned-pattern scan covered nothing."`
    (no policy_source).
    With files → scan `{status: FAIL if hits else PASS, language,
    files_scanned, hits:[{file,line,pattern,text}], policy_source:...}`.
  - Test re-execution:
    - If env `GKH_IN_AUDIT` set (truthy; in session env absent) →
      `test_check = {"status":"INCONCLUSIVE","note":"nested audit invocation skipped to prevent recursion","env_scrubbed":true}`.
    - Else `child_env = session env minus keys starting GKH_LLM_ plus
      GKH_IN_AUDIT="1"`. Note it includes GKH_SESSION_ID etc.
    - If `<root>/Cargo.toml` exists: `kernel._run(["cargo","test","--lib"],
      receipts, cwd=root, timeout=gate_timeout, env=child_env)`; KernelError →
      INCONCLUSIVE note `cannot re-execute tests: {exc}`, env_scrubbed true.
      Else result_line = last stdout line starting `test result:` or "";
      tails 2000; timed_out → INCONCLUSIVE note
      `test suite exceeded {gate_timeout}s gate timeout — not re-executed to completion`;
      rc nonzero → FAIL; else PASS. test_check key order: status, argv,
      returncode, timed_out, env_scrubbed:true, result_line (fallback
      `(timed out)` or `(no 'test result:' line in stdout)`), stdout_tail,
      stderr_tail, output_truncated, raw_output
      `"full output in provenance.commands"`; note appended only if set.
    - Elif `<root>/pyproject.toml` exists: `kernel._run(["uv","run","pytest",
      "tests/","-q"], receipts, cwd=root, timeout=gate_timeout, env=child_env)`.
      KernelError → same INCONCLUSIVE note. Else if `"Failed to spawn" in
      stderr` → INCONCLUSIVE note `"pytest not installed in project
      environment — tests were NOT re-executed"` with argv/returncode/
      timed_out/env_scrubbed/stdout_tail/stderr_tail/output_truncated/
      raw_output (no result_line). Else if timed_out → INCONCLUSIVE note
      timeout with result_line `(timed out)`. Else result_line = last reversed
      non-empty stripped stdout line containing any of `passed`, `failed`,
      `error`, `no tests ran` (or ""); tails; `has_failed = "failed" in
      result_line or "error" in result_line`; status = FAIL if rc != 0 or
      has_failed else PASS; key order status, argv, returncode, timed_out,
      env_scrubbed, result_line (fallback `(no summary line in stdout)`),
      stdout_tail, stderr_tail, output_truncated, raw_output.
    - Else `test_check = {"status":"INCONCLUSIVE","note":f"no Cargo.toml or pyproject.toml in {root}; no recognized build system — tests were NOT re-executed. No success is claimed.","env_scrubbed":true}`.
  - Claims: if `claims is not None` (even empty list → claims_check present
    with results []): for each claim `kernel._run(["sh","-c",claim.command],
    receipts, cwd=root, timeout=gate_timeout)`; `found =
    expected_substring in (stdout+stderr)`; `ok = found and not timed_out`;
    tails; entry key order `command, expected_substring, status:PASS/FAIL,
    returncode, timed_out, stdout_tail, stderr_tail, raw_output:"full output
    in provenance.commands"`; if not ok append `note`:
    `"timed out — claim could not be verified"` if timed_out else
    `"expected substring not found in the re-executed output; the actual output is recorded here and in provenance.commands."`;
    claims_check `{status: FAIL if any FAIL else PASS, results}`; only add to
    checks if claims_check not None.
  - Verdict precedence FAIL > INCONCLUSIVE > PASS over check statuses
    (`banned_scan`, `test_reexecution`, optional `claims`).
  - Failures list:
    - banned hits: `f"banned pattern {repr(h['pattern'])} at {h['file']}:{h['line']}"`
      (Python single-quoted repr of pattern);
    - test FAIL: `f"{' '.join(argv) or 'test re-execution'} failed (rc={returncode}{', timed out' if timed_out else ''}): {result_line}"`;
    - claims FAIL: `f"claim failed: {repr(command)} did not produce {repr(expected_substring)}"`.
  - Payload key order: `path` (root absolute), `verdict`, `verdict_tiers`
    `"PASS / FAIL / INCONCLUSIVE — no other tiers exist"`, `checks` (dict with
    banned_scan, test_reexecution, optional claims), `failures`,
    `env_scrubbed: true`, `note` `"deterministic floor only: mechanical scan +
    re-executed tests + re-executed claims. A PASS here is necessary, not
    sufficient — the LLM auditor pair is a later phase."`
  - Make response verb `audit_deliverables` with receipts (git + cargo/uv +
    claims) and budget; sealed receipts duration/hashes normalized.

---

## 6. Result JSON and snapshot

Raw result schema: `phase2/schemas/result.schema.json`. Raw results contain
real timestamps, real temp paths, raw durations and real receipt hashes.
Runner must not emit normalized placeholders.

Snapshot is taken after all operations (including failures):

1. `workspace_files`: walk workspace recursively, **do not follow symlinks**;
   skip top-level `.git/` and `.gkh/` directories. Sort paths lexicographically
   by workspace-relative POSIX path. For regular file:
   `{"bytes": file_size, "sha256": sha256_hex(bytes)}`. For symlink:
   `{"symlink": os.readlink(path)}` (raw target string). Directories omitted.
2. `sqlite_archives`: for every file matching `.gkh/**/*.db` (i.e. `.gkh/*.db`,
   `.gkh/**`; sorted relative path), open with SQLite read-only and for table
   names in order `["threads_archive", "thread_nodes_archive"]` that exist in
   `sqlite_master`:
   - `columns` = `PRAGMA table_info(<table>)` `name` values in cid order.
   - rows: `threads_archive` `SELECT thread_id,session_id,title,status,summary,
     invariants,node_ids,created_at,closed_at FROM threads_archive ORDER BY thread_id`;
     `thread_nodes_archive` `SELECT node_id,thread_id,kind,label,payload,
     created_at FROM thread_nodes_archive ORDER BY rowid`.
   - JSON value entries are raw SQL column values (strings/numbers/null);
     strings later normalized. Entry:
     `{"tables": [{"name": ..., "columns": [...], "rows": [[...], ...]}]}`.
   If no tables exist, `tables: []`. If SQLite open fails, harness/scenario
   operational error (exit 2) unless scenario intentionally corrupt? no
   scenario writes sqlite directly; corrupt DB not in slice.
3. `ledger_artifacts`: if `<workspace>/.gkh/ledger` exists, walk regular files
   recursively excluding directories; key = POSIX path relative to
   `.gkh/ledger` (e.g. `session.jsonl`, `receipts/<hash>.json`). Sorted map.
   - `.jsonl`: array of parsed JSON per nonblank line preserving line order;
     if a line fails JSON parse store `{"__unparseable__": <raw line without
     trailing \n>}`.
   - other `.json`: parsed JSON object/value; on parse failure store
     `{"__unparseable__": <raw text>}`.
4. `home_files`: walk `<TMP>/home` recursively, regular files only (no
   symlinks expected), sorted relative POSIX paths; entry
   `{"bytes", "sha256", "text"}` where `text` is UTF-8 string if size <= 65536
   and valid UTF-8, else `null`.
5. `temp_files`: sorted map of regular files directly under `<TMP>` not inside
   workspace/home/tmp/bin (e.g. fixture `temp_files` / outside probes):
   relative POSIX path -> `{"bytes","sha256"}`. Do not recurse into other
   runner dirs; only files whose first path component is not one of
   `{workspace_name, "home", "tmp", "bin"}` (recurse if fixture creates
   subdirs under `<TMP>`; include all such files).
6. `workspace_git_head`: run `git rev-parse HEAD` in workspace (timeout 10,
   no receipt) → stdout.trim() if rc 0 else null. Must equal `session.git_head`
   when fixture git existed and no commit mutation happened.

`session` echo in result: `workspace_name, project, session_id, cwd
(absolute), atheneum_db (absolute), git_head (string|null)`. `cwd` must be
resolved canonical path; `atheneum_db` constructed path (not necessarily
existing).

CLI contract:
- `phase2/parity/oracle_runner.py --input <scenario.json> --output <result.json>`
  (also `--output -` optional); exit 0 on completed scenario (even with per-op
  errors), 2 on scenario/schema/fixture/harness error with stderr diagnostic.
- `phase2/core-rs/target/{debug,release}/gkh-core-rs run-scenario --input
  <scenario.json> [--output <result.json>]`; default output stdout; same exit
  codes. Additional CLI: `--version` prints `gkh-core-rs 0.1.0 (gkh-phase2/1.0)`.
- `run-scenario` does not load expected outputs; differential comparison is
  done by `run_parity.py`.

---

## 7. Plugin boundary summary

Normative protocol is `phase2/BRIDGE_PROTOCOL.md`. For parity:

- Rust core owns the static at-rest registry (`list_plugins`, `status`
  listing, `plugin_manifest` registry fields), handle lazy-load state,
  quarantine state/refusal Response, `UnknownVerbError`/`UnknownPlugin` error
  strings, and **all** `Response` construction (`make_response`, budget
  truncation, provenance) for plugin verbs.
- `phase2/bridge/plugin_host.py` runs under
  `grounded-kernel/.venv/bin/python -u`, imports the **real**
  `grounded_kernel.plugins.{gitops,repomap,ci}` (and `_PLUGIN_REGISTRY` for
  metadata) via `PYTHONPATH=<repo>/grounded-kernel/src`; never copies plugin
  code; never imports subprocess for executing commands in the host. Tool
  calls from plugins go through sidecar→Rust `host.exec`; Rust executes
  `run_command` with session env and returns the sealed receipt; sidecar wraps
  receipt dicts into real `grounded_kernel.receipts.CommandReceipt` objects and
  returns them in the response descriptor; Rust validates they are receipts it
  issued for that invocation and uses them in `make_response`.
- Sidecar `ctx.respond(payload, receipts, budget)` returns a `BridgeResponse`
  capture (not a Python Response); plugin return value must be a
  `BridgeResponse`, otherwise Rust quarantines with the exact
  `PluginHandle` reason string.
- Sidecar fake kernel attributes for plugins:
  `_kernel._cwd = workspace absolute`, `_kernel._db = None`,
  `_kernel._atheneum_db = absolute path`, `_kernel._git_head = string|null`,
  `_kernel._dbs() -> {"atheneum": str}`, `ctx.verb_name = "<plugin>.<verb>"`,
  `ctx.config = {}`. `ctx.run(argv, receipts, timeout=None, cwd=None, env=None)`
  sends `host.exec`; `cwd` omitted/null → workspace; `timeout` omitted/null/0 →
  kernel timeout 60 (Python `timeout or self._timeout`); env must be omitted
  (denied if present unless policy allows; in-scope plugins omit it).
- Broker policy (default for Phase 2): allowlist executables
  `{"git", "bash"}` (argv[0] exact basename; `gitops`/`repomap` use `git`,
  `ci` uses `bash`); cwd must canonicalize inside canonical workspace; no
  shell is added by the broker; timeout default 60s; no env override; receipts
  are produced by the same `run_command`. Out-of-policy calls fail the bridge
  callback; sidecar raises `KernelError(message)` inside the plugin;
  Rust quarantines the handle with reason
  `"<plugin>.<verb> raised KernelError: <message>"` (honest refusal; see
  accepted deviation D-04 — Python oracle has no workspace containment).
- In-scope plugin behaviors:
  - `gitops.git_status/git_diff/git_log`: `Path(path).resolve()` against
    sidecar process cwd (= workspace), pass absolute cwd to broker; payload as
    in `plugins/gitops.py`; budget default 400; error payload `error` only on
    nonzero rc (`stderr or "git ... failed"`); `path` payload string is
    resolved absolute path (normalized `<TMP>/ws`).
  - `repomap.map_repo`: direct read-only filesystem scan of workspace +
    `git -C <target> rev-parse HEAD`, `rev-parse --abbrev-ref HEAD`, `status
    --porcelain` via broker (three receipts), default budget 800, payload
    fields as in `plugins/repomap.py` (language shares are rounded 4 decimal
    places; fixture uses exact binary fractions like 0.5/0.25). No magellan
    CLI.
  - `ci.ci`: resolves repo registry from
    `$HOME/.gkh/registry.json` (isolated home; fixture may populate
    `home_files`), default verify_cmd `cargo test --lib` if Cargo.toml else
    `.venv/bin/python -m unittest` if `.venv` dir else
    `python3 -m unittest`; runs `["bash","-c",cmd_str]` via broker at cwd
    target; writes full log
    `<TMP>/home/.gkh/logs/ci_<repo_basename>_<epoch_ms>.log` (direct Python
    file write in sidecar env HOME; content `CMD: ...\nRETURNCODE: ...\n---
    STDOUT ---\n...\n--- STDERR ---\n...\n`); parses test counts/failure
    signatures per `plugins/ci.py`; payload as in plugin with `log_path`
    (normalized epoch); `path=None` uses `ctx._kernel._cwd`; `duration_s` from
    output (fixtures make it deterministic via controlled printf output).

---

## 8. Normalization, seal verification, and comparison

`phase2/parity/run_parity.py` (with stdlib-only helpers in
`phase2/parity/normalizer.py`) is the only place normalization happens. It
must never call the oracle package to validate/parse; implement canonical
encoding and SHA-256 independently in the parity tool.

### 8.1 Per-side receipt seal validation (hard failure)

Walk the raw result:

- `operations[*].response.provenance.commands[*]`
- `operations[*]` where `op == "receipt_run"` and status ok → `value.receipt`
- `operations[*]` where `op == "receipt_seal"` and status ok →
  `value.sealed`
- For each receipt with nonempty `sha256`: recompute
  `sha256(canonical(body))` where body is the 11 fields with `sha256=""` and
  `prev_sha256` set to the receipt's raw `prev_sha256`; compare to raw
  `sha256`. If mismatch → record `seal_invalid` with operation index/id and
  mark scenario failed (even if Python/Rust normalized outputs would match).
- Receipt with empty `sha256` must have empty `prev_sha256` (in-process
  receipts); otherwise failed.
- For `receipt_seal`, `value.hash_valid` must match recomputation, and
  `value.sealed.sha256` must equal recomputed; if input prev nonempty, sealed
  `prev_sha256` equals input prev and hash includes it.
- Ledger input receipts (`ledger_append` args / journal `receipts`) are **not**
  seal-validated (fixtures may deliberately use synthetic hashes to test
  `_hash_receipt` precedence); `ledger_hash_receipt`/`ledger_hash_entry`
  outputs are compared exact and independently recomputable by the runner for
  diagnostics.
- Per-side ledger diagnostics (reported, not a hard failure by itself): parse
  final `.gkh/ledger/*.jsonl` artifacts; for each line with required keys
  check sequence/prev linkage/entry hash; for digest payloads re-hash
  `default_json(payload_full)` and compare `_digest`/`_bytes`/`_journal` raw
  path. Record booleans in report. (Tamper/corrupt cases are intentionally
  invalid; the oracle/Rust `ledger_verify` payload comparison is the tested
  contract.)
- `receipt_hash_validity` arrays in raw results must be recomputed by each
  runner over its own receipts; verify they equal runner's own validation
  (null for empty sha, true for valid; invalid would already fail).

### 8.2 Normalization (applied to both sides after validation)

Implement recursively over parsed JSON; apply to strings **and object keys**
(strings only; preserve object insertion order). Let `tmp_root` be per-side
`<TMP>` (derive from raw `session.cwd` parent; also its resolved realpath).

1. Temp paths: replace every occurrence of raw `tmp_root` and its realpath
   with `<TMP>` (longest first). Also replace the sidecar/workspace path if it
   differs only by resolved prefix.
2. OS error placeholders (applied to all strings):
   - parenthesized Python errno: regex `\(\[Errno \d+\] [^)]*\)` →
     `(<OS_ERROR>)`;
   - standalone OS error tail: regex `\[grounded-kernel\] OS ERROR: .*` →
     `[grounded-kernel] OS ERROR: <OS_ERROR>`;
   - ledger JSON parse detail: regex
     `(local journal is corrupt: .*?\.jsonl: ).*$` (DOTALL) →
     `\1<JSON_ERROR>` (apply after temp path replacement).
3. ISO timestamps: regex
   `\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})`
   → `<TIMESTAMP>` (all strings/keys).
4. CI log epoch: regex `(ci_[A-Za-z0-9_.-]+?)_\d{10,}\.log` →
   `\1_<EPOCH_MS>.log` (all strings/keys).
5. Receipts (only the validated receipt contexts from §8.1, not ledger
   fixture receipts):
   - if raw receipt `sha256` nonempty: set `sha256="<SHA256>"`,
     `duration_ms="<DURATION>"`, and if `prev_sha256` nonempty set
     `"<SHA256>"` (empty stays `""`). For `receipt_run` receipts, normalize
     `duration_ms="<DURATION>"` even when unsealed (OSError path); for
     `response` provenance in-process receipts (`sha256==""`) keep
     `duration_ms` exact (must be `1` or `0`) and hashes empty.
   - `receipt_seal.value.unsealed`: keep input duration_ms/hash as supplied
     (after global path/timestamp rules); `sealed` normalized as sealed.
   - Running `response.provenance.commands` receipts in `ledger_append`/
     `ledger_verify` responses from a present atheneum stub would be sealed
     (normalized same way).
6. Ledger journal artifacts (`snapshot.ledger_artifacts` keys ending
   `.jsonl` parsed line arrays): for each entry object set
   `entry_hash` → `"<ENTRY_HASH>"` if present, `prev_hash` →
   `"<ENTRY_HASH>"` if present (including genesis); keep `receipt_hashes`
   exact (these test canonical hashing), keep `payload._digest` and
   `payload._bytes` exact, keep `payload._journal` temp-normalized; journal
   `receipts` arrays are normalized only by global rules 1–4 (do not replace
   their supplied sha256/duration_ms).
7. Ledger operation response payloads: in `operations[*]` with
   `op == "ledger_append"` and ok, if `response.payload` has `entry_hash`,
   set it to `"<ENTRY_HASH>"` (it is derived from a volatile timestamp).
   `ledger_verify` payloads have no volatile hash fields. `ledger_hash_receipt`
   / `ledger_hash_entry` values remain exact hex.
8. Normalize `response` objects consistently: `response_str` and
   `response_repr` are strings produced by the core and get global rules
   1–4 only (plus no receipt/ledger hash rewrites inside the string! If a
   response payload embeds a timestamp/path, rule 3/1 handles it; embedded
   `entry_hash` inside `response_str` for ledger_append is volatile — handle
   by building `response_str` from the normalized `response.payload`? Define:
   after normalizing `response.payload` (including ledger_append entry_hash
   placeholder and any receipt nested in payload?), recompute expected
   `response_str`? No — the runner must compare the core's actual
   `response_str`; for ledger_append, normalize the known 64-hex value equal
   to raw payload.entry_hash wherever it appears in that operation's
   `response_str` to `<ENTRY_HASH>` as well. Do this by replacing exact raw
   entry_hash string in `response_str` for that operation. Similarly no other
   content-dependent hashes appear in response_str payloads.)
9. Do not normalize `plugins.listing` text containing `—`; only global
   rules. Do not normalize fixed scenario data hashes/digests/bytes; they must
   match exactly.

Comparison: recursively equal types/values; JSON object order irrelevant for
normalized result objects, array order significant. `response_str`/
`response_repr`/`response.payload` preserve their own internal ordering as
string/value content.

### 8.3 Shadow/compare harness contract

`phase2/parity/run_parity.py`:

```
phase2/parity/run_parity.py --scenario <file> [--scenario <file> ...]
phase2/parity/run_parity.py --all [--scenario-dir <dir>]
    [--rust-bin <path>] [--oracle-python <python>] [--timeout 120]
    [--json-out <file>] [--md-out <file>] [--keep-tmp]
```

- Defaults: rust bin `phase2/core-rs/target/debug/gkh-core-rs` (resolved
  repo-root relative), oracle python `grounded-kernel/.venv/bin/python`,
  scenario dir `phase2/parity/scenarios`, timeout 120 s per side.
- `--all` runs every `*.json` in scenario dir sorted; `--scenario` runs given
  files in order (repeatable). Paths may be absolute or repo-relative. A case
  id may be passed as `--scenario <id>` resolving to
  `<scenario-dir>/<id>.json`.
- For each scenario: invoke oracle runner and Rust binary with `--input
  <file> --output <fresh temp file>`; capture exit code/stderr; parse result;
  perform §8.1 validation then §8.2 normalization on each side; diff.
- Report JSON (`gkh-parity-report/1.0`):
  `{schema_version, generated_at, oracle_python, rust_bin, summary:{total,
  passed, failed, harness_errors}, scenarios:[{id, file, passed, exit_codes:
  {oracle,rust}, seal_validation:{checked_hashes, invalid:[...]}, ledger_diag:
  {oracle,rust}, divergences:[{path, oracle, rust}] (first 25), error}]}`.
  Markdown report: table of scenario id/status/divergence count/first
  divergence path plus summary; optional `--md-out`.
- Exit codes: 0 all scenarios pass; 1 at least one normalized divergence or
  seal failure; 2 harness/setup error (missing binary, bad scenario schema,
  runner crash/timeout, unreadable result). Print one-line summary per
  scenario and final `SUMMARY total=.. passed=.. failed=.. harness_errors=..`.
- `run_parity.py` must be stdlib-only and runnable with system `python3` (it
  spawns the oracle venv Python; it must not import `grounded_kernel`).
- Temp roots created by runners under `TMPDIR`/system temp; `--keep-tmp`
  prints paths. No network; no writes outside temp/report paths.

---

## 9. Must-match vs accepted-deviation table

### 9.1 Must match (normalized byte/structural equality)

| Surface | Requirement |
| :--- | :--- |
| Receipt sealing | `canonical` body bytes and SHA-256 exact; `prev_sha256` chain; sealed/unsealed placement (in-process `read/write/patch/edit` unsealed with `duration_ms` exact 1 and empty hashes; subprocess receipts sealed with prev "") |
| `run_command` | argv passed without shell; cwd; stdout/stderr full text; exit codes; stdin recorded; timeout `-1`, `timed_out:true`, exact TIMEOUT marker appended; missing-executable `KernelError` teaching prefix + shell-syntax hint; other OS errors shape |
| Responses | `to_dict` fields/values, `token_estimate` (default separators + ensure_ascii), `estimate_method`, `truncated`, mutation of payload, list pop/string half-shrink order and tie rules, exact marker string, `ok`, `__repr__`, `__str__` (indent 2, key order, ensure_ascii), Provenance validation error strings |
| Context graph | compile strings full/pruned (tiers, bullets `•`, blank lines, budget arithmetic `max(100,max_tokens-used-200)`), summary card, export/merge/archive_rejected outputs, node/thread projections, SQLite table DDL/columns/rows/logical content, error strings |
| Ledger | canonical hashes (`_hash_receipt`/`_compute_entry_hash` exact), journal line JSON structure/key order/default spacing, receipt store files and names, 16,000-char threshold and `_digest`/`_bytes`/`_journal`, local-first write before absent-DB response, all verify verdict/reason strings/order |
| Kernel verbs | Exact payload key order/content for `status`, `read` (saturation/hot cache/missing/aliases), `write`/`patch`/`edit` (containment/symlink/placeholder/empty/fuzzy/hints/receipts), `exec` (shell/argv/tail/budget), `search` (argv/order/limits/saturation), kernel thread wrappers, `list_plugins` |
| Audit | Scan file discovery/order/pattern order/hits; git changed file receipts; test branch selection (`Cargo.toml` > `pyproject.toml` > INCONCLUSIVE); child env (`GKH_LLM_*` stripped, `GKH_IN_AUDIT=1`); claims execution/results; verdict precedence; failures strings; payload key order |
| Plugins (bridged) | Listing at rest (13 entries, sorted, token_estimate); manifests/VERBS/loaded/quarantine fields; namespaced verb dispatch/errors; brokered commands argv/cwd/records; payloads of gitops/repomap/ci; plugin response through core budget/receipts/provenance |
| Errors | Logical error types/messages (UnknownVerb/UnknownPlugin/ValueError/TypeError/KernelError) after placeholders only where §8.2 specifies |

### 9.2 Accepted deviations (normalized placeholders / excluded bytes)

| ID | Difference | Handling |
| :--- | :--- | :--- |
| D-01 | Temp paths differ per runner | `<TMP>` replacement incl. realpath |
| D-02 | Timestamps (now) differ | `<TIMESTAMP>` |
| D-03 | Subprocess `duration_ms`, sealed receipt hashes, ledger entry/prev hashes differ across runs | Per-side seal/chain validation, then `<DURATION>`/`<SHA256>`/`<ENTRY_HASH>`; deterministic hash outputs/digests remain exact |
| D-04 | Rust bridge enforces workspace containment, executable allowlist, no env override, max frame/timeouts; Python oracle plugins have no host containment | In-scope scenarios stay within policy. Rust-only bridge tests assert denial/quarantine; outside-policy behavior is an intentional stricter security deviation (owner: bridge implementer). Not a parity scenario |
| D-05 | OS errno wording; Python `FileNotFoundError` text; JSONDecodeError detail in corrupt-journal reason | Normalized by §8.2 regexes; teaching prefix/suffix/hint must match |
| D-06 | SQLite physical file bytes / page layout | Excluded; logical schema/columns/rows compared |
| D-07 | CI log filename epoch ms and `log_path` | Filename epoch normalized `<EPOCH_MS>`; log content compared via `home_files` |
| D-08 | Scenario floats needing Python exponent formatting | Out of fixture scope (G-09); not accepted silently in outputs |
| D-09 | Python `errors="replace"` exact U+FFFD count on invalid UTF-8 byte streams vs Rust `from_utf8_lossy` | Fixtures use valid UTF-8 / ASCII; invalid-byte replacement divergence is documented risk, not exercised |
| D-10 | Plugins can bypass bridge by importing `subprocess` directly (Python plugin code is trusted in-repo code) | In-scope plugins call only `ctx.run`; bridge gate AST-scans these modules. Arbitrary untrusted plugin sandboxing is out of Phase 2 scope |
| D-11 | Present-atheneum / live magellan integration | Rust implements ledger CLI call shape with `run_command`; only absent-DB local-first is required for G2; live services out of scope |

---

## 10. Error vocabulary (exact, in-scope)

- `UnknownVerbError` unknown plugin:
  `Unknown plugin {name!r}. Registered plugins: atheneum, ci, context_manage, envoy, gitops, llmgrep, magellan, memoria, mirage, repomap, scaffold, splice, web`
  (sorted names; `{name!r}` Python single-quoted repr).
- `UnknownVerbError` unknown verb on loaded plugin:
  `Unknown verb {verb!r} on plugin {plugin!r}.\nValid plugin verbs:\n` +
  lines `f"  {usage_line}"` joined by `\n` in module `VERBS` insertion order.
- `KernelError` unknown verb on Kernel (if unit-tested): suggestion via
  Python `difflib.get_close_matches(name, VERBS, n=1)` and valid verb lines
  from full VERBS table (not required by scenario slice; Phase 0 fixture pins).
- Context errors: list in §5.3.
- Write/patch/edit errors: list in §5.5.
- Audit validation errors: §5.5.
- Ledger verify reasons: §5.4 (note ledger payload `verdict` is `PASS`/`FAIL`/`INCONCLUSIVE`; `Response.ok` is `false` only if payload has truthy `error`, so FAIL verdict responses are still `ok:true` unless error key exists).
- Plugin quarantine refusal payload (built by Rust `make_response` verb
  `"<plugin>.<verb>"`, empty receipts, budget 300, key order):
  ```json
  {
    "plugin": "<plugin>",
    "verb": "<verb>",
    "quarantined": true,
    "error": "plugin '<plugin>' is quarantined; its results are not served. This is an honest refusal, not a plugin answer.",
    "original_failure": "<quarantine_reason>",
    "guidance": "quarantine is not deletion: fix the plugin module and re-register it (k.plugins.register(...)) to lift the quarantine. Do not work around it by calling the plugin's underlying tools blindly."
  }
  ```
  Quarantine reasons (sidecar supplies failure kind; Rust formats exact):
  import error `import of {module} failed: {TypeName}: {msg}`; contract
  validation `contract violation at load: {joined "; "}`; invoke exception
  `{plugin}.{verb} raised {TypeName}: {msg}`; non-response return
  `{plugin}.{verb} returned {TypeName}, not a Response; plugin output must
  flow through ctx.respond() so the provenance and budget machinery applies`.
  Listing after quarantine: `{name} — QUARANTINED ({reason})`.

---

## 11. Fixture/runner invariants (avoiding flaky parity)

- Factories/fixtures must not depend on host wall time, host git config, real
  `$HOME`, network, locale, or terminal width.
- Stub CLIs used in audit/ci tests live in `<TMP>/bin` (fixture `bin_files`),
  are executable shell scripts that use only `sh`/`printf`/`cat`/`env`
  builtins, and emit fixed text/exit codes (no timers, no PIDs, sorted output).
- `git` fixture commits use fixed author/committer identities and dates; both
  runners run the same git version on the same host, so commit hashes and
  `git_status`/`git_log`/`git_diff` output match exactly (if environment
  causes git fixture hash divergence, that is a harness/scenario bug, not an
  accepted deviation).
- `grep` output ordering follows the host grep; both runners use identical
  argv and fixture files, so output is identical on the same host. Cases
  avoid ambiguous multi-file ordering assumptions where possible (single
  matching file or fully deterministic grep order).
- Timeout cases use commands that emit no partial output (`sh -c 'sleep 5'`,
  timeout 1) to avoid partial-read race differences.
- No scenario exercises the LLM endpoint, daemon, external atheneum/magellan
  binaries, or dynamic plugin code; those are Phase 2 gaps.
