# GKH Python Parity Surface Inventory (Phase 0)

Oracle: `grounded-kernel` submodule, Python package `grounded-kernel==0.4.0`
(`grounded-kernel/pyproject.toml`, `src/grounded_kernel/__init__.py:26`).
All paths below are relative to `grounded-kernel/`; `src/grounded_kernel/` is
abbreviated `gk/`. Line numbers were read from the working tree at the time of
this inventory. Python remains the behavioral oracle until the Rust
implementation passes `experiments/conformance/runner.py`.

Conformance corpus built alongside this inventory:
`experiments/conformance/` (19 real fixture cases, see that directory's
`README.md` and `last_run.txt`).

---

## 1. Public Python API

Top-level exports (`gk/__init__.py:7-61`):

- Connection: `connect() -> Kernel` (`gk/kernel.py:123-199`), `Kernel`,
  `VERBS` (`gk/kernel.py:52-118`).
- Responses/receipts: `Response`, `Provenance` (`gk/responses.py`),
  `CommandReceipt` (`gk/receipts.py:24-72`).
- Errors: `KernelError`, `UnknownVerbError` (`gk/errors.py:8-17`).
- Plugins: `PluginManager` (`gk/plugins/__init__.py:368-558`).
- Endpoints/LLM: `Endpoint`, `HealthReport`, `ChatResult`, `ProbeResult`,
  `RouteError`, `Router` (`gk/endpoint.py`).
- Persistence/factory: `HandoffManifest`, `run_gkh_pipeline`
  (`gk/pipeline.py:43-84,554`), `EpisodeCheckpoint`, `CheckpointManager`,
  `CheckpointError`, `CheckpointIncompatibleError` (`gk/checkpoint.py`),
  `QAVerdict`, `QAResult`, `run_qa_phase` (`gk/qa.py:27-62,298`),
  `RepoRegistry`, `format_registry_report` (`gk/registry.py`),
  `TrackMetadata`, `PlanReceipt`, `compute_execution_order`, `scan_tracks`,
  `run_work_order_queue`, `format_queue_board` (`gk/queue.py`).
- Not re-exported at top level but public modules: `receipts`, `responses`,
  `ledger`, `context_graph`, `compaction`, `driver`, `daemon`, `remote`,
  `llm`, `audit`, `audit_security`, `auditor_pair`, `skills`, `rules`,
  `events`, `hooks`, `guards`, `cold_store`, `evaluation`, `efficiency`,
  `worktree_manager`, `hardware_lock`, `spawn_worker`, `evolution/*`.

`connect()` resolution (`gk/kernel.py:123-199`):

1. `remote is not None` -> `RemoteKernelProxy(endpoint=remote, auth_token=...)`.
2. `project_or_db` is `None` -> standalone workspace `Kernel(db=None,
   project=Path(cwd).name)`.
3. `project_or_db` looks like a path/suffix `.db`/has separator/absolute ->
   must exist and start with SQLite header `b"SQLite format 3\x00"` (rejects
   empty/non-SQLite files with `KernelError`).
4. Otherwise treats it as a project name at
   `~/.magellan/<project>/<project>.db`; missing DB raises a teaching
   `KernelError` listing available projects.

`Kernel` public surface: 80 public methods/properties, of which 65 are the
canonical `VERBS`; 15 are non-verb helpers/properties:
`db`, `project`, `verbs`, `cold_store`, `hot_cache`, `plugin`,
`plugin_manager`, `has_hot_cache`, `is_hot_cache_hit`, `map_hunks`, `ping`,
`discover_calibration_pairs`, `unregister_plugin`, `verify_recipe_candidate`,
`inspect_tree` (verified by AST enumeration). Session id is
`GKH_SESSION_ID` or `<project>-session` (`gk/kernel.py:348`). `Kernel.__init__`
runs `git rev-parse HEAD` via `run_command` to set `_git_head`
(`gk/kernel.py:349-352`).

---

## 2. CLI Commands (`gk/cli.py`)

Entry point: `gkh = "grounded_kernel.cli:main"` (`pyproject.toml`).
`parse_args` (`gk/cli.py:261-376`) defines:

| Command | Required args | Optional args / behavior |
| :--- | :--- | :--- |
| `run` | `--task` | `--target`, `--wall-clock` (float), `--verify-cmd`, `--turns` (int), `--force`. Checks PID lock `.gkh.pid` and LLM `/health` (`cli.py:633-662`). |
| `evolve` | `--task`, `--verify-cmd` | `--target`, `--targets` (comma), `--forever`, `--wall-clock` default 28800.0, `--turns-per-gen`, `--max-stagnation-per-target` default 3, `--max-iterations`, `--force`. |
| `pipeline` | none (spec/task optional) | `--spec`, `--task`, `--repo` (registry), `--targets`, `--verify-cmd`, `--max-iterations` default 5, `--turns-per-gen`, `--mock`, `--cited-symbols`/`--symbols`, `--resume`/`-r`, `--campaign-id`, `--force`. |
| `queue` | none | `--status`, `--once`, `--tracks-dir`, `--plan`, `--dry-run`, `--max-iterations`, `--turns-per-gen`, `--mock`, `--force`. |
| `registry` | sub-action `add\|list\|remove` | `add name path --verify-cmd --kernel-patterns`; `remove name`. `add` maps repo via `k.map_repo` to suggest verify command/kernel patterns (`cli.py:406-466`). |
| `qa` | `--verify-cmd`, `--targets` | `--spec` default `spec.md`, `--task-id` default `manual_qa`, `--receipt`, `--cited-symbols`. |
| `status` | none | `--efficiency`, `--campaign`, `--all`, `--live`. Non-efficiency prints walk-away status + `results.tsv` summary + git branch/log (`cli.py:120-192,517-528`). |
| `inspect` | none | Calls `k.status(budget=1000)` and prints payload JSON (`cli.py:546-551`). |
| `eval` | `battery` choice `efficiency-battery` | `--limit` default 5, `--output` JSONL. |
| `daemon` | none | `--host` default `0.0.0.0`, `--port` default 9090, `--workspace` default `.`, `--auth-token`. No PID lock/LLM health check (`cli.py:385-403`). |

Health check (`gk/cli.py:35-84`): GET `<base>/health` (3s), fallback
`<base>/v1/models`, fallback POST `/chat/completions` with `max_tokens: 1` if
`GKH_LLM_API_KEY` and `GKH_LLM_MODEL` are set. On failure, `run/pipeline/queue`
print `❌ [GKH HEALTH REFUSAL] ...` and exit 1. PID lock is `<cwd>/.gkh.pid`;
refuses if PID is alive unless `--force` (`cli.py:87-117`).

---

## 3. Daemon / Remote Endpoints

Daemon (`gk/daemon.py:19-120`), stdlib `ThreadingHTTPServer`:

- `GET /health` and `GET /ping` -> HTTP 200
  `{"status":"ok","workspace":...,"timestamp":<epoch float>,"load_avg":[...]}`;
  other GET -> 404 `{"error":"Not Found"}`.
- `POST /v1/rpc` or `/` JSON-RPC 2.0 `{jsonrpc, method, params, id}`:
  - Bearer auth when `auth_token` configured: exact `Authorization: Bearer
    <token>`; mismatch -> 401 `{"error":"Unauthorized: invalid or missing
    Bearer token"}`.
  - Invalid JSON -> 400 `{"error":"Invalid JSON payload: ..."}`.
  - `hasattr(kernel, method)` false -> 400 JSON-RPC error code `-32601`,
    message `Method '<m>' not found on Kernel`.
  - Success -> 200 `{"jsonrpc":"2.0","result":<Response.to_dict()|{"result":...}>,"id":...}`.
  - Exception -> 500 code `-32603`, message `str(ex)`.
  - `log_message` suppressed.
- Server init connects a workspace kernel and scavenges ephemeral worktrees
  (`daemon.py:105-120`).

Remote proxy (`gk/remote.py`):
`RemoteKernelProxy(endpoint, auth_token, timeout=60)`. Every RPC POSTs to
`<endpoint>/v1/rpc`, with HTTP timeout `max(timeout, params.timeout + 15)`.
Auth 401 -> `PermissionError("Remote daemon rejected authentication token.")`;
HTTP error -> `KernelError("Remote daemon error (HTTP <code>): <body>")`;
transport -> `KernelError("Failed to connect to remote GKH daemon at ...")`;
RPC error -> `KernelError("Remote Kernel execution error: ...")`.
Explicit wrappers: `read`, `write`, `edit`, `patch`, `exec`, `verify`,
`search`, `investigate`, `ping`; `__getattr__` forwards any other method.
**Parity note:** proxy reconstructs `CommandReceipt` omitting `sha256` and
`prev_sha256` (`remote.py:72-82`), so round-tripped receipts lose seals;
`token_estimate` is recomputed locally (`remote.py:91`) instead of trusting the
server value.

---

## 4. Verb Enumeration

### 4.1 Core `VERBS` (65 names, `gk/kernel.py:52-118`)

Dispatch: Python attribute access on `Kernel`; unknown attributes first check
`PluginManager.find_verb_owner` (flat unique plugin verb), then raise
`UnknownVerbError("Unknown verb '<name>'. Did you mean '<closest>'?\nValid verbs:\n...")`
using `difflib.get_close_matches` over `VERBS` (`gk/kernel.py:429-445`).

Categories:
- **File/process workspace**: `read`, `edit`, `write`, `patch`, `exec`,
  `build_tool`, `status`, `search`, `map_repo`, `scaffold`, `git_status`,
  `git_diff`, `git_log`, `git_commit`, `ci`, `verify`, `review_changes`,
  `rerun`, `spawn`.
- **Code graph / context**: `context`, `investigate`, `impact`, `navigate`,
  `compile_context`, `open_thread`, `close_thread`, `recall_thread`,
  `inspect_node`.
- **Audit / ledger / evaluation**: `audit_deliverables`, `audit_security`,
  `audit_wiring`, `ledger_append`, `ledger_verify`, `audit_pair`,
  `adversarial_review`, `record_review`, `record_cheat`, `settle_interventions`.
- **Memory / recall**: `recall`, `recall_lineage`, `mistakes`, `recall_tasks`,
  `recall_wiki`, `recall_recent`, `recall_fact`, `recall_rules`,
  `rule_outcome`, `dream`.
- **LLM / math**: `serve`, `guided_serve`, `math`.
- **Skills / plugins / evolution**: `learn_skill`, `verify_skill`,
  `list_skills`, `get_skill`, `run_skill`, `list_plugins`, `register_plugin`,
  `register_plugin_code`, `load_persisted_plugins`, `evolve_skill`,
  `evolve_plugin`, `compose_plugin`, `digest_failures`, `propose_edits`.

Note several `VERBS` entries are thin Kernel wrappers over plugin verbs:
`map_repo`/`discover_calibration_pairs` -> repomap (`kernel.py:1186-1200`),
`scaffold` (`kernel.py:1202`), `git_*`/`ci` -> gitops/ci plugins.

### 4.2 Feature-gated/extra public methods not in `VERBS`

`map_hunks`, `ping`, `inspect_tree`, `unregister_plugin`,
`discover_calibration_pairs`, `verify_recipe_candidate` plus properties.

### 4.3 Plugin-contributed verbs (`gk/plugins/__init__.py:44-158`)

Static at-rest registry (13 plugins, 35 verbs), lazy-imported on first call:

| Plugin | Source | Verbs |
| :--- | :--- | :--- |
| `atheneum` | `gk/plugins/atheneum.py:15-32` | `thread`, `tasks`, `task_done`, `digest` |
| `envoy` | `gk/plugins/envoy.py:31-47` | `send_message`, `messages`, `heartbeat`, `agents` |
| `context_manage` | `gk/plugins/context_manage.py:31-46` | `context_inspect`, `context_manage` |
| `magellan` | `gk/plugins/magellan.py:12-28` | `find`, `refs`, `navigate`, `impact` |
| `mirage` | `gk/plugins/mirage.py:11-27` | `cfg`, `paths`, `hotspots`, `cycles` |
| `llmgrep` | `gk/plugins/llmgrep.py:11-24` | `search` |
| `splice` | `gk/plugins/splice.py:11-24` | `patch` |
| `memoria` | `gk/plugins/memoria.py:32-49` | `calc`, `memorize`, `recollect`, `solve`, `check_invariants` |
| `web` | `gk/plugins/web.py:25-43` | `search`, `fetch` |
| `repomap` | `gk/plugins/repomap.py:32-41` | `map_repo`, `discover_calibration_pairs` |
| `scaffold` | `gk/plugins/scaffold.py:21-29` | `scaffold` |
| `gitops` | `gk/plugins/gitops.py:23-34` | `git_status`, `git_diff`, `git_log`, `git_commit` |
| `ci` | `gk/plugins/ci.py:21-29` | `ci` |

`plugins/router_shadow.py` is **not in `_PLUGIN_REGISTRY`** and declares
`VERBS = {}` (`router_shadow.py:20-32`); it is called directly by the driver
for shadow logging (`driver.py:29`), never via the plugin manager.

Flat dispatch (`k.<verb>` without `k.plugins.<plugin>.`): enabled only when
exactly one registry entry claims the verb and `Kernel` class has no method
with that name (`plugins/__init__.py:503-534`). Collisions (e.g. `search`
claimed by `llmgrep` and `web`, plus core `search`; `patch`, `scaffold`,
`map_repo`, `ci`, `git_*`, `navigate`, `impact`) remain namespaced-only.
`PluginHandle.verbs` triggers `_load()`; `PluginManager.listing()` never
imports modules and advertises quarantined handles as
`"<name> — QUARANTINED (<reason>)"` (`plugins/__init__.py:488-501`).

Plugin runtime context (`plugins/__init__.py:161-191`): `ctx.verb_name` is
`"<plugin>.<verb>"`; `ctx.run(argv, receipts, timeout=None, cwd=None, env=None)`
delegates to `kernel._run`; `ctx.respond(payload, receipts, budget)` calls
`make_response`.

---

## 5. Response / Provenance / CommandReceipt Contracts

### 5.1 CommandReceipt (`gk/receipts.py:24-72`)

Frozen dataclass fields, in `to_dict()` order:
`argv: list[str]`, `cwd`, `returncode`, `stdout`, `stderr`, `started_at`
(ISO-8601 UTC `datetime.now(timezone.utc).isoformat()`), `duration_ms`,
`timed_out` default `False`, `stdin` default `""`, `sha256` default `""`,
`prev_sha256` default `""`.

Hashing (`receipts.py:40-57`): body is all 11 fields with `argv` as list,
`sha256` reset to `""`, and `prev_sha256` set to the argument. Canonical JSON:
`json.dumps(body, separators=(",", ":"), sort_keys=True)`, UTF-8, SHA-256
hexdigest. No trailing newline. `seal()` returns a replaced immutable receipt.

**Important reality check:** only receipts produced by `run_command` are
sealed. Kernel in-process receipts for `read`, `write`, `patch`, `edit`,
magellan-unavailable synthetic receipts, and `_magellan` failure receipts are
constructed with `sha256 == ""` and `prev_sha256 == ""`
(`kernel.py:465-475,598-608,681-690,811-821,934-943`). This is pinned in
conformance case `kernel_file_verbs`.

`run_command(argv, cwd, timeout, env=None, input_text=None)`
(`receipts.py:83-190`):
- Uses `subprocess.Popen(..., stdout=PIPE, stderr=PIPE, stdin=PIPE iff
  input_text is not None else None, text=True, errors="replace",
  start_new_session=True)`.
- On normal completion records `returncode`, full raw stdout/stderr (never
  truncated on receipt), `stdin=input_text or ""`, `duration_ms=int(monotonic
  delta * 1000)`, sealed with `prev_sha256=""`. Non-zero exits do **not**
  raise.
- Timeout: kills process group with `SIGKILL`, waits up to 1s for partial
  output, returns `returncode=-1`, `timed_out=True`, and appends
  `\n[grounded-kernel] TIMEOUT after {timeout}s; output above is partial.` to
  stderr; still sealed.
- Missing executable (`FileNotFoundError`): raises `KernelError` with message
  `required CLI not found on PATH: '<name>' (<exc>). The kernel orchestrates
  real local CLIs; install it or fix PATH.` plus, if argv[0] contains any of
  `| > ; & ' " ( )`, the shell-syntax hint starting ` The command contains shell
  syntax (pipes/redirects/quotes) — k.exec does NOT run a shell...`.
- Other `OSError`: returns receipt `returncode=-1`, stderr
  `[grounded-kernel] OS ERROR: <exc>`, unsealed.
- `BaseException` (e.g. guard signal): kills process group then re-raises.
- `_as_text` decodes bytes UTF-8 with replacement; `None` -> `""`.
- `parse_tool_json(stdout)` scans each `{`/`[` and returns first raw-decoded
  JSON value, else `None` (`receipts.py:194-207`).

### 5.2 Provenance (`gk/responses.py:29-55`)

Dataclass fields: `commands: list[CommandReceipt]`, `timestamp: str`
(non-empty required), `dbs: dict`, `git_head: str | None`. Validation
(`__post_init__`):
- non-string/empty timestamp -> `KernelError("Provenance requires a non-empty timestamp.")`
- commands not a list of `CommandReceipt` -> `KernelError("Provenance.commands must be a list of CommandReceipt objects; hand-written provenance is a kernel bug.")`
`to_dict()` serializes commands via receipt `to_dict`, copies `dbs`.

### 5.3 Response (`gk/responses.py:58-113`)

Dataclass fields in constructor order: `verb`, `payload`, `provenance`
(required positional, no default), `token_estimate`, `budget`,
`truncated`, `estimate_method = ESTIMATE_METHOD` where
`ESTIMATE_METHOD = "len(json.dumps(payload)) // 4 — heuristic chars-to-tokens estimate"`.

- `ok` property: `not bool(payload.get("error"))`.
- `receipts` property -> `provenance.commands`.
- `__getitem__`: slice returns `str(self)[slice]`; otherwise `payload[key]`.
- `get`/`__contains__`: payload dict only.
- `to_dict()` key order: `verb`, `payload`, `token_estimate`,
  `estimate_method`, `budget`, `truncated`, `provenance`.
- `__repr__`: `<Response {verb}: ~{n} tok (budget {budget})[ truncated], {k} receipts>`
  (note single leading space before `truncated`).
- `__str__`: `json.dumps(payload, indent=2, default=str)`.
- `_estimate(payload)`: `len(json.dumps(payload, default=str)) // 4` (no
  `sort_keys`, default separators).
- `make_response` builds payload -> `enforce_budget` mutates payload in place
  -> `Provenance(timestamp=now UTC isoformat)` -> `Response(token_estimate=...)`.

### 5.4 Budget / truncation algorithm (`gk/responses.py:120-186`)

`enforce_budget(payload, budget)`:
1. Loop up to 100,000 while `_estimate(payload) > budget`:
   - Find longest list anywhere (depth-first dict values/list items; ties keep
     first encountered). If longest list has `len > 1`, `pop()` its last item.
   - Else find longest string value in dict keys excluding `truncation_note`.
     If length > 80, replace it with its first `len // 2` characters.
   - Else stop.
2. If anything shrunk: set `payload["truncated"] = True` and
   `payload["truncation_note"] = f"payload exceeded budget={budget} tokens ({ESTIMATE_METHOD}); list items and/or string content were dropped. Re-call with a larger budget or a narrower query for the rest."`
   then run `_shrink` a second time to absorb marker cost.
3. Returns the boolean `truncated` from the first shrink pass (a payload that
   only becomes over budget due to the marker is still reported truncated;
   marker is never removed even if it exceeds the budget floor).
Consumers like `k.exec` independently tail-truncate raw stdout/stderr to 2000
chars via `_tail` (`kernel.py:242-245,962-963`).

---

## 6. SQLite Schemas and Persistence Paths

### 6.1 SQLite tables

1. **Thread archive** — default `<kernel_cwd>/.gkh/archive.db`
   (`kernel.py:369-378`), created on demand by `ContextGraph.close_thread` /
   `archive_rejected_subthread` (`context_graph.py:467-535`):
   - `threads_archive(thread_id TEXT PRIMARY KEY, session_id TEXT, title TEXT,
     status TEXT, summary TEXT, invariants TEXT, node_ids TEXT, created_at
     TEXT, closed_at TEXT)`
   - `thread_nodes_archive(node_id TEXT PRIMARY KEY, thread_id TEXT, kind TEXT,
     label TEXT, payload TEXT, created_at TEXT)`
   - `invariants`, `node_ids`, `payload` stored as `json.dumps(...)` strings.
     Writes use `INSERT OR REPLACE`, parent dirs auto-created.
2. **Evolution organisms/lineage** — `~/.atheneum/evolution_log.db`
   (`evolution/learning_log.py:139-233`):
   - `organisms(id TEXT PK, parent_id TEXT, task_id TEXT, iteration INTEGER,
     strategy_summary TEXT, target_files TEXT, reproduction_code TEXT,
     reproduction_passed INTEGER, patch_diff TEXT, test_output TEXT,
     fitness REAL, status TEXT, reflection TEXT, tokens_used INTEGER,
     created_at TEXT, recall_calls INTEGER DEFAULT 0, recall_tokens_injected
     INTEGER DEFAULT 0, prompt_tokens INTEGER DEFAULT 0, completion_tokens
     INTEGER DEFAULT 0, driver_recall_calls INTEGER DEFAULT 0,
     model_recall_calls INTEGER DEFAULT 0, recall_empty_calls INTEGER DEFAULT 0,
     driver_recall_empty_calls INTEGER DEFAULT 0, model_recall_empty_calls
     INTEGER DEFAULT 0, mandates_injected INTEGER DEFAULT 0, amnesia_steers
     INTEGER DEFAULT 0, route_telemetry TEXT DEFAULT '{}', gcot_interventions
     TEXT DEFAULT '[]', tool_mode TEXT DEFAULT 'codeblock')` + indexes
     `idx_task(task_id)`, `idx_parent(parent_id)`; additive `ALTER TABLE`
     migrations catch `OperationalError`.
   - `lineage_nodes(id TEXT PK, kind TEXT, name TEXT, payload TEXT, created_at
     REAL)`
   - `lineage_edges(id TEXT PK, source TEXT, target TEXT, relation TEXT,
     payload TEXT, created_at REAL)` + indexes `idx_edge_src`, `idx_edge_tgt`,
     `idx_edge_rel`.
3. **FTS trace log** — `~/.atheneum/gkh_traces.db`
   (`evolution/log_store.py:28-67`):
   - `traces(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, task_id
     TEXT, turn INTEGER, command TEXT, stdout_sample TEXT, stderr_sample TEXT,
     diff_sample TEXT, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)`
   - virtual table `traces_fts USING fts5(command, stdout_sample,
     stderr_sample, diff_sample, content='traces', content_rowid='id')`
   - trigger `traces_ai AFTER INSERT ON traces` populates FTS.
4. **Magellan project DB** — `~/.magellan/<project>/<project>.db` (or explicit
   path), validated only by SQLite header in `connect()`. Pipeline fallback
   creates `<cwd>/.gkh/kernel.db` with `meta(key TEXT, val TEXT)`
   (`pipeline.py:486-498`), and `_provision_magellan_db` may invoke `magellan
   init/watch`.
5. **Atheneum DB** — `~/.atheneum/atheneum.db` (`kernel.py:45`), accessed
   **only through the `atheneum` CLI** by kernel/plugins (AGENTS.md invariant);
   explicit override via `connect(atheneum_db=...)`.
6. **OpenCode evaluation DB** — read-only `~/.local/share/opencode/opencode.db`
   (`opencode_eval.py:37-53`) for the efficiency battery.

### 6.2 Files and JSON/text artifacts

- Ledger: `<cwd>/.gkh/ledger/<session_id>.jsonl` (append-only; each line entry
  plus `payload_full` and `receipts`), `<cwd>/.gkh/ledger/receipts/<sha256>.json`
  (`ledger.py:152-177`). Atheneum chain key `ledger_<session_id>`, scope
  `session`, stored via `atheneum memory-store/memory-get`.
- Compaction CCR cache: `<cwd>/.gkh/cache/ccr/<sha256>.txt`, atomic tmp write +
  `os.replace`, size cap default 256 MiB overridable `GKH_CCR_MAX_MB`
  (`compaction.py:24-27,86-145`).
- Repo registry: `~/.gkh/registry.json` (indent=2), override
  `GKH_REGISTRY_PATH` (`registry.py:15-42`). Entry keys `name`, `path`,
  `verify_cmd` (default `cargo test --lib`), `env`, optional `kernel_patterns`.
- CI logs: `~/.gkh/logs/ci_<repo_name>_<epoch_ms>.log` (`plugins/ci.py:115-121`).
- Persisted dynamic plugins: `~/.grounded_kernel/plugins/<name>.py` (override
  `persist_dir`) (`plugins/__init__.py:440-446,470-472`).
- LLM traces: `<cwd>/data/traces/<content_sha256>.json` (indent=2,
  sort_keys=True) + ledger entry `kind="llm_trace"`
  (`kernel.py:1473-1503`).
- Campaign evaluations: `<cwd>/.gkh/campaigns/<campaign_id>/evaluation.json`
  (`evaluation.py:160-165`).
- Episode checkpoints: `<cwd>/data/episodes/<campaign_id>.json`, atomic
  write-temp + fsync + replace, contract version 1
  (`checkpoint.py:19-21,113-195`).
- Pipeline: `handoff_manifest.json` at completion (`pipeline.py:679-681`),
  `qa_receipt_<task_id>.md` (`qa.py:308,608-611`), templates loaded from
  `pipeline_templates/{director,investigator,mutator,qa}.md` plus scoped verb
  signatures (`pipeline.py:87-118`).
- Queue: `<track>/metadata.json` read/written (`queue.py:135-156`), slug
  directories under `conductor/tracks` or `--plan`.
- Rules: `<cwd>/data/rule_graph_seed.json` read/atomic-rewrite
  (`rules.py:472-615`).
- Evolution exports: `~/.gkh/training-corpus/v1/` (`evolution/export.py:74-78`).
- Results ledger: `<cwd>/results.tsv` (TSV with header; statuses `keep` /
  `discard` / `base`) read by CLI status/efficiency and evolution.
- Walk-away signals: `<cwd>/.gkh.pid`, `.evolution_state.json`,
  `.stop_evolution` (`cli.py:127-171`).
- Router shadow log: `~/.gkh/router_shadow_log.jsonl` (`router_shadow.py:23,53-54`).
- Worktrees: default `/tmp/gkh-worktrees/<repo_name>/<session_id>` with branch
  `gkh-ephemeral-<session_id>` (`worktree_manager.py:19-43`).
- Hardware lock default `/tmp/gkh-gpu.lock` (`hardware_lock.py:16,68-69`).
- Spawn temp manifest: `tempfile.mkstemp(suffix=".json", prefix="gkh-spawn-")`
  (`kernel.py:2625`).

---

## 7. Verdict / Status / Error Vocabularies

- QA/audit verdicts: exactly `PASS`, `FAIL`, `INCONCLUSIVE`
  (`qa.py:27-30`, `audit.py:58`, `audit_security.py:98`). Audit semantics:
  `FAIL` any failed check; `INCONCLUSIVE` check could not run or warning-level
  findings (security); `PASS` only when every check ran clean
  (`audit.py:8-20`, `audit_security.py:15-27`).
- Ledger verify verdicts: `PASS` / `FAIL` / `INCONCLUSIVE` (`ledger.py:242-349`).
  FAIL reasons: `local journal is corrupt: <path>: <exc>`,
  `sequence gap detected at index <i>: expected <seq>, got <seq>`,
  `broken prev_hash linkage at index <i> (seq <seq>)`,
  `hash mismatch at index <i> (seq <seq>): tampered data`.
  INCONCLUSIVE reason: `unknown or empty session chain`.
- `HandoffManifest.status`: `READY`, `IN_PROGRESS`, `DONE`, `FAILED`
  (`pipeline.py:52`). `divergence_status`: `VERIFIED`,
  `NOT_INDEPENDENTLY_VERIFIED`, `SKIPPED_NON_KERNEL`, `FAILED` (`pipeline.py:68`).
- `TrackMetadata.status`: `READY`, `IN_PROGRESS`, `DONE`, `FAILED`, `BLOCKED`
  plus parser-produced `ERROR` (`queue.py:18,50-56`). Track types: `feature`,
  `port`, `bug-hunt`, `improvement`, `refactor`; invalid types fall back to
  `feature`. Missing metadata on spec track, corrupt metadata, missing targets
  -> `ERROR` with teaching `failure_reason` (`queue.py:135-254`).
- Driver episode statuses: `DONE`, `UNKNOWN` (only honored at/after min turns
  and with concrete reason, `driver.py:1118-1139`), plus non-DONE terminal
  statuses including `INFRA_ERROR` and `TRUNCATION_LOOP` on control-token leak
  strike 3 / repeated length truncation (`INVARIANTS.md:180-190`). Guard-blocked
  tool calls raise `ToolBlocked`; timeouts raise `ToolTimeout` rendered as
  `TOOL_TIMEOUT`.
- Campaign statuses: `RESOLVED`, `UNRESOLVED`, `STOPPED_BY_SIGNAL`,
  `ITERATION_LIMIT`, `ELITISM_RESTORE_FAILED`
  (`evolution/supervisor.py:1075,1247-1285,1535-1541`). Gate decisions:
  `ACCEPTED`, `REJECTED`, `QUARANTINED` (`evolution/gate.py:36,191-281`).
- Thread statuses: `OPEN`, `RESOLVED`, `ARCHIVED`, `REJECTED`
  (`context_graph.py:30-34`); close always sets `ARCHIVED` and summary card.
  Task ledger steps: `PENDING`, `IN_PROGRESS`, `DONE` (`context_graph.py:37-40`).
- `context_manage` actions and segment policy: see
  `plugins/context_manage.py:41-47,163-337` (pin/unpin/demote/summarize-request).
- Error classes and canonical strings:
  - `KernelError`, `UnknownVerbError` (`errors.py:8-17`).
  - `LedgerJournalCorrupt` (`ledger.py:18-19`), `CCRIntegrityError`
    (`compaction.py:63-64`), `CheckpointError`,
    `CheckpointIncompatibleError` (`checkpoint.py:28-37`), `LLMError`
    (`llm.py:21-23`), `RouteError` (`endpoint.py:70-75`), `ToolBlocked`
    (`driver.py:139-145`), `ToolTimeout` (`guards.py:43-49`).
  - Selection of exact teaching strings: provenance errors above; read
    missing `file not found: <path>` (`kernel.py:557-563`); workspace escape
    `refused: '<path>' resolves outside the workspace (<cwd>). write() only
    creates/modifies files inside the current workspace.` (`kernel.py:646-655`);
    placeholder patch `[HARNESS INTERVENTION] '<path>' is a placeholder variable
    name...` (`kernel.py:712-722`); empty patch
    `refused: target is empty...` (`kernel.py:724-743`); edit empty search
    `refused: search string is empty. edit() requires non-empty search text.`
    (`kernel.py:853-859`); read saturation
    `HARNESS_READ_SATURATION_LIMIT` / search saturation
    `HARNESS_SEARCH_SATURATION_LIMIT` (`kernel.py:523-543,1142-1150`).
  - `connect` DB errors: empty file / missing SQLite header / missing project
    DB with `Build one: magellan watch --root ./src --db ...`
    (`kernel.py:156-188`).
  - LLM missing env error dict: `{"error": "Missing required LLM environment
    variables (GKH_LLM_BASE_URL, GKH_LLM_API_KEY, GKH_LLM_MODEL)"}`
    (`llm.py:269-270`).

---

## 8. Environment Variable Precedence and Endpoint/LLM Behavior

### 8.1 LLM configuration (`gk/llm.py`)

Per-parameter resolution order (`llm.py:91-121`):
1. explicit function argument (non-None);
2. phase-scoped `GKH_LLM_<PHASE.upper()>_<PARAM>` (`BASE_URL`, `API_KEY`,
   `MODEL`);
3. global `GKH_LLM_<PARAM>`.

Other env vars:
- `GKH_LLM_TIMEOUT` default 300 (`llm.py:272`).
- `GKH_LLM_MAX_TOKENS` default 2048 (also defaulted by `driver.py:285-288`
  via `os.environ.setdefault` at import time! Base URL default
  `http://127.0.0.1:8080/v1`, key `none`, model hardcoded `/home/feanor/...`
  — a machine-specific import-time side effect; parity risk).
- Temperature: phase `GKH_LLM_<PHASE>_TEMPERATURE`, else
  `GKH_LLM_TEMPERATURE`, else Kimi coding endpoints/models forced to `1.0`,
  else `0.0` (`llm.py:276-298`). `GKH_DRIVER_TEMPERATURE` overrides driver
  temperature (`driver.py:1288-1300`).
- `GKH_LLM_STREAM` default `"1"`; falsy values `0/false/False/no/NO` disable
  (`llm.py:306`). Streaming sends `stream_options.include_usage=true`, parses
  SSE `data:` lines, accumulation of content/reasoning/tool_calls deltas,
  marks `usage.stream_interrupted` if no `[DONE]`, etc. (`llm.py:332-496`).
- `GKH_LLM_REASONING_EFFORT`; `off`/`none` also sends
  `chat_template_kwargs.enable_thinking=false` (`llm.py:60-74,308`).
- `GKH_TOOL_CALLING` `auto`/`on`/`off`: switches native OpenAI function
  calling vs Python code blocks (`llm.py:186-245`, `driver.py:1270-1284`).
- `GKH_SERVER_N_CTX` overrides server context probe; otherwise probe `/props`
  at root first then suffixed path; local fallback 32768, remote None
  (`llm.py:153-182,125-151`).
- Reasoning content wrapped as `<thought>\n...\n</thought>` before `content`
  (`llm.py:317-323,356-360,454-460`).
- `GKH_MATH_BASE_URL` default `http://127.0.0.1:8081`, POST `/v1/calc`
  (`kernel.py:46,1593-1648`).
- `GKH_SESSION_ID` overrides kernel session id (`kernel.py:348`).
- `GKH_PROJECT` delivered to spawned worker env (`spawn_worker.py:23`,
  `kernel.py:2639-2641`).
- `GKH_TOOL_TIMEOUT_POLICY`, `GKH_REPEAT_BLOCK_AFTER` (6),
  `GKH_REPEAT_ABORT_AFTER` (12 unattended), `GKH_GATE_GUARD` (`guards.py:240-290`).
- `GKH_PRUNE_TOKENS` (`0`/`off` disables), `GKH_CCR_MAX_MB` (`compaction.py:92,376-391`).
- `GKH_CTX_BUDGET_TOKENS` overrides `ContextPager.max_prompt_tokens`; else
  `int(0.75 * probed n_ctx)`, local fallback 24000, remote 48000
  (`driver.py:620-639`).
- `GKH_COMPACTION_MANDATE` default on (`driver.py:777`), `GKH_MAX_TURNS`,
  `GKH_TURNS_PER_GEN`, `GKH_MIN_TURNS_UNKNOWN`, `GKH_WALL_CLOCK`,
  `GKH_IN_AUDIT` (blocks nested audit? `audit.py:297`).
- `GKH_REGISTRY_PATH`, `GKH_ENVOY_ADDR`, `GROUNDED_AGENT_ID`,
  `GKH_MEMORIA_BRIDGE`, `GKH_MEMORIA_STORE`, `GKH_MEMORIA_API`,
  `GKH_ROUTER_PREDICT_BIN`/`GKH_ROUTER_BIN`, `GKH_ROUTER_SHADOW_LOG`,
  `STRIX_NPU_BASE_URL`.
- `HF_HOME` is **set** by `swebench_runner.py:25` at import.

### 8.2 Endpoint / Router (`gk/endpoint.py`)

- `Endpoint(base_url, name, route)` route must be `igpu` or `npu` else
  `ValueError(f"route must be one of {ROUTES}, got {route!r}")`; `base_url`
  rstrip `/`; `root_url` strips trailing `/v1beta` or `/v1`.
- `health(ep, timeout=5)`: tries `{root}/health`, then `{base}/health` if
  different, then `{base}/models`; returns `HealthReport` never raises. 200 =>
  available; non-200 reason `HTTP <status> from <url>`; transport reason
  `TypeName: msg`.
- `props` calls `probe_server_props`; `context_window` reads
  `default_generation_settings.n_ctx` or `n_ctx`.
- `chat(ep, messages, timeout=300, **kw)`: POST `{base}/chat/completions`,
  `model` defaults to `GKH_LLM_MODEL`, passes extra fields verbatim (note: no
  Authorization header added here, unlike `llm.complete`), returns `ChatResult`
  including `content`, `reasoning_content`, `usage`, `finish_reason`,
  wall-clock tok/s, error dict never raises.
- `speed_probe`: health then a 32-token generation; verifies usage carries
  `completion_tokens`.
- `Router.from_env()`: `GKH_LLM_BASE_URL` -> `env-igpu`, `STRIX_NPU_BASE_URL`
  -> `env-npu`. `pick(preference="auto", min_context=0)` validates preference,
  filters route, health + context window checks, auto picks largest context,
  ties prefer NPU; failure raises `RouteError(reasons)` message
  `no endpoint qualifies: {...}`.
- CLI health check has separate defaults (`GKH_LLM_BASE_URL` default
  `http://127.0.0.1:8080` without `/v1`; `cli.py:35-84`), and status/inspect
  defaults differ (`kernel.py:3103` default `http://127.0.0.1:8080/v1`). These
  default inconsistencies are parity traps.

### 8.3 Driver/LLM behaviors

- System prompt is a pure function `build_episode_system_prompt`
  (`driver.py:1141-1197`), includes rules, required `DONE`/`UNKNOWN` line,
  minimum UNKNOWN turn, verb usage lines, plugin verb lines. Prompt-mass
  ratchet in `INVARIANTS.md:195-199`.
- Code extraction: supports fenced ```python blocks, raw code block AST
  validation, XML tool call extraction, strips `<thought>`
  (`driver.py:291-451,1110`).
- Native tool calling (`tool_mode="auto"|"native"|"codeblock"`): phase-scoped
  schemas from `tool_schemas.py` (`PHASE_VERBS` 5 phases, <=12 verbs, <=120
  char descriptions, kwarg aliases for `read.start_line/end_line`), on 400/tool
  error falls back to codeblock (`driver.py:1270-1284,1577-1580`).
- Tool execution routes through HookBus waterfall `"tools/execute"`; guard set
  installed via `build_interceptor_guards`: `RepeatToolGuard`,
  `TimeoutPolicyGuard` (SIGALRM per-verb deadlines; default read 120, search
  300, patch/write/edit 120, `*` 1800; unenforced off main thread), and
  `GateTouchGuard` (blocks mutating verbs on protected test/gate/oracle files)
  (`guards.py:37-40,119-292`, `driver.py:148-183`).
- Episode loop enforces DONE only with receipt/verify gate and mechanical task
  ledger (`context_graph.py:51-143`), UNKNOWN turn+reason gates, auto-close
  when model runs verify_cmd green after a successful mutation, control-token
  leak strikes -> `INFRA_ERROR`, `finish_reason=="length"` loop ->
  `TRUNCATION_LOOP`, wall-clock budget, and optional audit_on_done
  verify + audit_pair + ledger (`driver.py:1200-2311`).

---

## 9. Plugin Manifest / Loading Contract and Dynamic Python Execution

Contract (`gk/plugins/__init__.py:1-23,44-158,234-290`):
- Static registry maps `name -> {module, purpose, verbs:{verb:usage}}`; it
  duplicates each module's `manifest()` purpose and `VERBS` map **by hand** so
  at-rest listing does not import modules. A drift is only detectable after
  load; conformance case `plugin_manifest_contract_actual` pins equality for
  atheneum.
- Module contract: callable `manifest()` returning dict with non-empty `name`
  and `purpose`; non-empty `VERBS` dict `verb -> usage string`; every verb name
  must be a module-level callable.
- Load path (`PluginHandle._load`, lines 234-290): if module path ends `.py` or
  contains `/`, loads from file via `importlib.util.spec_from_file_location`;
  otherwise `importlib.import_module`. Import errors and contract violations
  mark the handle quarantined (does not raise at handle load; `register_code`
  raises if newly registered handle is quarantined).
- Invocation (`__getattr__`, lines 316-359): unknown verb raises
  `UnknownVerbError("Unknown verb '<v>' on plugin '<p>'.\nValid plugin verbs:\n...")`;
  calls `fn(ctx, *args, budget=budget, **kwargs)`. Exception or non-`Response`
  result quarantines plugin, returning a refusal `Response` with payload
  `{plugin, verb, quarantined: True, error: "plugin '<p>' is quarantined; its
  results are not served. This is an honest refusal, not a plugin answer.",
  original_failure, guidance}` under verb `"<plugin>.<verb>"`, budget 300,
  empty receipts. Later calls repeat refusal. Re-registering (same name)
  replaces handle and lifts quarantine.
- Quarantine is sticky only per manager/handle; `register(name, module,
  purpose, dynamic=False)` requires non-empty string name; `PluginManager.plugin`
  reconstructs handle when `config` kwargs passed. `checkpoint()`,
  `rollback_to_checkpoint()`, `unregister_plugin()` manage **dynamic** registry
  only (`_dynamic_registry`), though `unregister_plugin` pops any registry entry.
- `register_code(name, code, purpose=None, persist_dir=None)` (`lines 420-468`):
  validates `ast.parse(code)` (syntax error -> `KernelError("Plugin code syntax
  error: <e>")`), persists `<dir>/<name>.py` (default
  `~/.grounded_kernel/plugins`), derives default purpose `Dynamic plugin
  <name>`, registers with path module, forces `_load`, raises
  `KernelError("Plugin <name> quarantined on registration: <reason>")` if
  quarantined. Existing file overwritten; no atomic write; filename comes
  straight from `name`.
- `load_persisted_plugins(plugins_dir=None)` scans `*.py` sorted, skips names
  starting `__` or already registered, registers each as `Persisted plugin
  <stem>` (does not validate/load until used; returns count of attempted
  registrations).
- **Major parity risk:** dynamic plugins execute arbitrary Python in the host
  process with full OS permissions, no sandbox, no permission manifest, no
  resource limits, and direct access to kernel internals (`ctx._kernel`).
  Reproducing this in Rust requires an embedded CPython or Python sidecar
  bridge; a pure Rust core cannot implement `register_plugin_code`/
  `build_tool`/`evolve_plugin`/`compose_plugin` semantics natively without a
  Python runtime. Plugin code also may call `ctx.run` (receipted) or import
  `subprocess`/filesystem directly (unbrokered), so host-owned guarantees are
  only as strong as plugin cooperation. `build_tool` prepends a manifest
  header when `"manifest("` or `"VERBS"` absent (`kernel.py:967-979`).

---

## 10. Prompt / Context Budgeting / Compaction / Driver Behaviors

- **Driver system prompt**: pure builder as above; pipeline phase templates
  loaded from `pipeline_templates/<phase>.md` and appended with scoped
  `VERBS` lines for `PHASE_VERBS` (`pipeline.py:87-118`, `tool_schemas.py:13-20`).
- **ContextPager** (`driver.py:620-839`):
  - `max_prompt_tokens`: explicit arg > `GKH_CTX_BUDGET_TOKENS` >
    `int(probe_server_context_window()*0.75)` > 24000 local / 48000 remote.
  - `page_messages(messages, current_turn)`: if estimated tokens
    `sum(len(content)//4) <= max_prompt_tokens`, returns full-fidelity
    `{role, content}` copies (retains `<think>`). If over budget and <=4
    messages: strip old assistant `<thought>`, truncate old heavy user
    observations. Otherwise keep first two messages, move intermediate turns
    into `ColdStore.record_turn`, build structured compaction card
    (`[COMPACTED PREVIOUS TURNS CONTEXT GRAPH]`), optionally append
    `[CONTEXT COMPACTED]` mandate when `GKH_COMPACTION_MANDATE` on, cap card
    chars to `min(16384, max(1200, int(max_prompt_tokens * 2.0)))` eliding read
    contents, reset read-refusal counters, keep last two messages full (old
    assistant thinking stripped, heavy user truncated to at most
    `max(100, min(max_prompt_tokens // 2, 4096))` tokens from tail).
  - `PagerSessionView` exposes segment structure (`system_prompt`, compacted
    etc.) to `context_manage` plugin (`driver.py:841-923`).
- **CompactionEngine / CCRStore** (`compaction.py`):
  - Token estimator `len(str(text)) // 4`.
  - `prune_observation` under threshold returns unchanged; JSON dict/list prunes
    only `stdout`/`stderr`/`output` string fields recursively; text prune stores
    original in CCR first, keeps head/tail ~35% of `threshold*4` chars each
    (clipped long lines >500 chars to 300 + marker + last 150), keeps unique
    error/exit lines up to 20% budget matching `_KEEP_RE` (error/failed/failure/
    fatal/panic/traceback/exception/assert/exit code/returncode), emits markers
    with `[CCR sha256=... lines=... bytes=...]`.
  - `compact_messages`: copies input, prunes messages index>=2 with role
    tool/user at threshold (256 emergency / 2000 default); emergency additionally
    drops oldest whole turn groups (aligned at assistant messages, never first
    two or newest group) when total exceeds `target_tokens`, caches removed
    originals JSON in CCR, replaces with one user card, updates CompactionResult
    counts and `ccr_sha256`. `assert_balanced` enforces tool_call/tool_result
    pairing. Overflow detection `is_context_overflow` on 413 or 400 matching
    regex (`compaction.py:34-61`).
  - `build_compaction_engine`: None if no workspace or `GKH_PRUNE_TOKENS`
    disabled; threshold from env or 2000.
- **Ledger/context archive** details in sections 5-6 above.

---

## 11. External Dependencies / CLI Requirements / Platform Behavior

- Python >= 3.11, package has **zero runtime Python dependencies**
  (`pyproject.toml`; stdlib only). Dev dependency `pytest>=8`; tests use
  `unittest` too.
- External binaries called through `run_command` (all must exist on PATH for
  those code paths; missing executable raises `KernelError`):
  `git`, `grep`, `bash`, `atheneum`, `magellan`, `mirage`, `llmgrep`,
  `splice`, `memoria` bridge (env override; default hardcoded absolute path in
  `plugins/memoria.py:39-62`), `curl` (envoy plugin HTTP), `cargo`/`pytest`
  for repo gates, `llama-server`/OpenAI-compatible server for LLM, optional
  router predictor binary, optional `gitleaks`-style scanning is pure Python
  regex (no binary).
- Platform specifics:
  - POSIX process groups and signals: `start_new_session=True` +
    `os.killpg(..., SIGKILL)` (`receipts.py:113,130`); `fcntl.flock` hardware
    lock (`hardware_lock.py:3,46`); `signal.SIGALRM`/`setitimer` guards
    (`guards.py:104-165`); default worktree path `/tmp/gkh-worktrees/...`
    (`worktree_manager.py:24`); `os.getloadavg` guarded by hasattr
    (`daemon.py:42`, `kernel.py:999`). Windows is not supported natively.
  - CLI uses emoji glyphs and exact strings (`cli.py`, `registry.py`,
    `pipeline.py`); terminal/encoding differences are platform-dependent.
  - Shelling out through `bash -c` for string `k.exec` and `ci`/`qa` verify
    commands (`kernel.py:956`, `plugins/ci.py:108`, `qa.py:335`) assumes POSIX
    bash.
  - `HUNK`/grep output line endings are platform/POSIX grep dependent.
- Tests: `tests/` uses `unittest`, `tests/wiring`, `tests/integration`;
  optional live LLM tests skip when unavailable (`tests/README.md`).

---

## 12. Explicit Parity Definition Table

| Surface | Parity requirement | Rationale / notes |
| :--- | :--- | :--- |
| `CommandReceipt.seal()` hash over fixed field values | **Byte-identical** canonical JSON body and SHA-256 hex digest | Pinned by `receipt_seal_deterministic`, `ledger_hash_contract`. Sort keys, compact separators, UTF-8. |
| `Response.to_dict`, `__repr__`, `__str__`, budget truncation algorithm and marker string | **Byte-identical** for fixed payload/budget/receipts | Pinned by `response_envelope_budget`. Mutation of input payload, pop-from-end list shrinking, half-string shrink >80, marker never removed. |
| Provenance validation errors and `to_dict` shape | **Byte-identical** message/string; structural equality for error type | Pinned by `response_provenance_contract`. |
| `run_command` semantics (argv, no shell, stdin, timeout marker, exit codes, KernelError text) | **Structural equivalence + exact canonical fields**; stderr/stdout bytes identical for deterministic commands; `FileNotFoundError` OS error text may differ by Python/platform but teaching prefix/hint must match | Pinned by receipt cases. `started_at`, `duration_ms`, sealed hash vary per run and are normalized; runner verifies hash self-consistency. |
| `ContextGraph` compile string, summary card, export JSON, SQLite table schemas/rows | **Byte-identical** compile/card/JSON with timestamps normalized; SQLite schema/column order exact, row values normalized | Pinned by `context_graph_archive`. Real temp SQLite exercised. |
| Ledger journal JSONL structure, receipt hash, entry hash, verify verdict/reasons | **Byte-identical** hashing for fixed inputs; structural + ordered field equivalence for journal entries (timestamps/hashes normalized only in real-run case); exact verdict/reason strings | Pinned by `ledger_hash_contract` and `ledger_append_verify_journal`. Local-first behavior and tamper detection must match. |
| Plugin manifest/VERBS/listing/quarantine payloads and error strings | **Byte-identical** manifest/listing/refusal payload strings; structural equivalence for dynamic Python execution | Pinned by `plugin_manifest_contract_actual`, `plugin_dynamic_lifecycle`. Actual Python code execution/quarantine semantics are required; language/runtime differences handled by a compatibility boundary (embedded CPython or sidecar). |
| CLI argparse namespaces, help subcommand set, exit codes, status report formatting | **Structural equivalence** for parse namespaces/choices; **byte-identical** status report text and error markers except temp paths | Pinned by `cli_parse_and_help`, `cli_status_report`. Help/usage wording may be structurally equivalent provided all documented commands/options/exit codes match. |
| Error payloads for unknown verb/plugin, missing files, refusals | **Byte-identical** message text where deterministic | Pinned by `error_negative_verbs`. |
| LLM config precedence, missing-env error, local URL classification, router errors, endpoint root URL | **Byte-identical** resolved values/messages; network responses **structural equivalence** with honest unavailability | Pinned by `llm_endpoint_config`. Actual network latency/HTTP reason text may vary. |
| Compaction prune output, CCR sha256/lines/bytes, slice, integrity error, emergency drop cards | **Byte-identical** for fixed input/threshold; file mtimes/eviction order platform-dependent | Pinned by `compaction_ccr`. |
| File verbs `read`/`write`/`patch`/`edit`/`search`/`exec` payloads and receipt fields | **Byte-identical** payloads and in-process receipt shapes (including unsealed empty `sha256`/`prev_sha256`); subprocess receipt volatile fields normalized | Pinned by `kernel_file_verbs`. Search line formatting depends on system `grep` output. |
| Timestamps, temp paths, PIDs, duration_ms, ephemeral subprocess receipt hashes, epoch times | **Accepted platform-dependent / normalized difference** | Deterministically normalized by conformance runner; deterministic fixtures pin exact hashes separately. |
| OS error wording (`errno`, signal wording), absolute tool default paths (`/home/feanor/...` in driver/memoria/router_shadow), `/tmp` worktree paths, platform load averages | **Accepted difference**, must preserve semantics and teaching structure | Documented parity risk: hardcoded developer paths flow into defaults/env setdefault. |
| Promotion of plugins/daemon/LLM/network integrations | **Structural equivalence**; live external service calls honestly SKIP/available=false when absent | No fake network/local LLM in conformance fixtures. |

---

## 13. Prioritized Slice Recommendations for Phase 2

**Slice A (start here, highest value/lowest ambiguity):**
1. `receipts.py`: `CommandReceipt`, canonical `seal`, `run_command` process
   execution/timeout/missing-executable semantics, `parse_tool_json`.
2. `responses.py`: `Provenance`, `Response`, `make_response`,
   `enforce_budget` byte-identical.
3. Conformance harness first: run Python oracle cases in `experiments/conformance`
   and compare Rust output via the same normalization rules.

**Slice B (core memory/evidence path):**
4. `context_graph.py`: `ContextGraph` open/add/edge/compile/close/archive/
   recall/inspect, `ThreadStatus`, SQLite schema exactness, `MechanicalTaskLedger`.
5. `ledger.py`: `_hash_receipt`, `_compute_entry_hash`, local journal-first
   append/verify, receipt store, digest form (>16,000 chars), tamper failures.
6. `compaction.py`: `CCRStore`, `CompactionEngine` prune/emergency drop (pure
   deterministic subset; strongly useful for token-budget parity).

**Slice C (dispatcher + file verbs):**
7. `Kernel` dispatch/error shapes and a minimal verb set: `status`, `read`,
   `write`, `patch`, `edit`, `exec`, `search` (plus `compile_context`/
   `ledger_append`/`ledger_verify` wrappers).
8. Match `Kernel.__getattr__`, flat plugin ownership lookup, `UnknownVerbError`
   suggestion/usage text, workspace boundary refusal, saturation limits.

**Slice D (boundaries after core):**
9. CLI `parse_args` + `status` formatting; daemon `/health`,`/ping`,`/v1/rpc`
   JSON-RPC envelope and `RemoteKernelProxy` (note receipt seal loss risk).
10. Plugin compatibility boundary: Python sidecar/embedded CPython for dynamic
    plugin code, manifest/VERBS/quarantine machinery in Rust (decide detailed
    isolation/permission rules before implementing arbitrary code).
11. LLM endpoint router/config and driver/ContextPager only after core contracts
    are frozen; these depend on environment/network and have the most
    platform-sensitive behavior.

---

## 14. Verification Notes / Known Parity Risks

- **In-process receipts unsealed**: `read/write/patch/edit` receipts have empty
  `sha256`/`prev_sha256`; only `run_command` receipts are sealed. Rust must
  either preserve this observable field pattern or version the contract
  explicitly. `RemoteKernelProxy` also drops seals on reconstructed receipts.
- **Payload mutation**: `make_response` mutates caller payload during truncation.
- **Import-time env side effects**: `driver.py:285-288` (and `ab_eval.py:17-20`)
  call `os.environ.setdefault` with machine-specific `/home/feanor/...` model.
  `swebench_runner.py:25` sets `HF_HOME`. A Rust process should not silently
  inject these defaults unless intentionally matching driver import behavior.
- **Hardcoded paths**: `memoria.py` default bridge/store, `router_shadow.py`
  default binary `/home/feanor/...`, worktree `/tmp`, hardware lock `/tmp`.
- **Duplicate plugin metadata**: `_PLUGIN_REGISTRY` duplicates each module's
  `manifest()`/`VERBS` by hand; drift risk (`plugins/__init__.py:36-43`).
- **Dynamic code execution**: plugin code and `build_tool`/`evolve_plugin`/
  `compose_plugin` run arbitrary Python in-process; major security and parity
  boundary. Plugins can bypass `ctx.run` by importing `subprocess` directly.
- **Ledger local-first quirk**: `ledger_append` writes local journal even when
  atheneum DB is missing, then returns `available: false`; `ledger_verify`
  can still PASS from local journal. Must preserve if byte parity desired.
- **ContextGraph compile**: Tier 3 output headroom is only a budget subtraction
  (`-200`), not a separately rendered tier; after close `active_thread_id=None`
  means compile uses all in-memory nodes including archived ones. No tier
  ordering guarantee beyond insertion order of dicts.
- **Receipt hash excludes duration?** No — `duration_ms` is part of hash body;
  that is why run_command hashes are volatile and cannot be pinned across runs.
- **LLM defaults inconsistent**: CLI health default `http://127.0.0.1:8080`
  vs driver `http://127.0.0.1:8080/v1` vs `endpoint.chat` no auth header vs
  `llm.complete` bearer auth; preserve each path or explicitly reconcile in a
  documented deviation.
- **Platform**: POSIX-only primitives (signals, process groups, `fcntl`,
  `bash`, `grep`, `/tmp`). Rust implementation targeting macOS/Linux should
  mirror behavior; Windows requires separate parity decision.
- **Fixtures verified locally** with
  `grounded-kernel/.venv/bin/python experiments/conformance/runner.py`
  (19 passed, 0 failed, 0 skipped; see `experiments/conformance/last_run.txt`
  and `last_run.json`). Regenerate expected values only from the Python oracle
  with `--regenerate` after reviewing diffs; never hand-edit expected JSON.
