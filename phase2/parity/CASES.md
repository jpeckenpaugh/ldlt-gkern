# GKH Phase 2 Parity Scenarios (cases)

Scenarios are authored as `phase2/parity/scenarios/<id>.json` conforming to
`phase2/schemas/scenario.schema.json`. `phase2/parity/run_parity.py --all`
runs every scenario through both `phase2/parity/oracle_runner.py` (Python
oracle) and `gkh-core-rs run-scenario` (Rust), validates receipt seals per
side, normalizes per `PARITY_CONTRACT.md` §8, and fails on any divergence.
Each case below specifies fixture, operations, and required pinned
expectations. Example values are guidance for fixture authoring; expected
values are **always** defined by the oracle differential — never invent
outputs by hand.

Global requirements for every case:

- Raw result conforms to `result.schema.json`; normalized result matches
  exactly; no seal validation failure; both exit 0.
- No access to real `$HOME`, network, LLM, external atheneum/magellan unless
  a case explicitly creates a stub in `bin_files`.
- Timestamps/temp paths/durations/hashes normalized only as allowed in §8.
- Scenario JSON key order preserved end-to-end (do not sort keys when writing
  scenario files; insertion order is observable in payload dumps and
  `response_str`).

---

## A. Receipts and responses

### C01 `receipts_seal_chain`
**Fixture:** empty workspace.
**Ops:**
1. `receipt_seal` with fixed receipt:
   `argv=["probe","--flag","é—😀"]`, `cwd="<fixture-cwd-constant>"` (use a
   literal constant string like `/fixture/cwd`, not a temp path),
   `returncode=3`, `stdout="ok\nline\t\"q\" \\ end"`, `stderr="err 😀"`,
   `started_at="2026-01-01T00:00:00+00:00"`, `duration_ms=7`,
   `timed_out=false`, `stdin="in\nput"`, `prev_sha256=""`.
2. Same receipt with `prev_sha256="a"*64`.
3. `receipt_seal` with input `sha256="deadbeef"` (pre-set) and prev `""`.
**Required expectations:** `canonical` escaping of non-ASCII/astral/control
characters exact (oracle-compatible SHA-256); `sealed.sha256` identical across
sides and valid per runner recomputation; `unsealed.sha256` reflects input
(`""` or `"deadbeef"`); `sealed.prev_sha256` equals arg; `hash_valid=true`;
`deterministic=true`; `prev_chain_changes_hash=true`; second seal hash differs
from first. `duration_ms` in unsealed/sealed stays input value in raw result;
normalizer only replaces sealed receipt duration with `<DURATION>`/hash with
`<SHA256>` (so deterministic hash equality is verified by runner recomputation,
not by string compare).

### C02 `receipts_run_success_stdin_exit`
**Fixture:** empty workspace, `workspace_files: {"in.txt": "hello"}`.
**Ops:**
1. `receipt_run` `argv=["printf","%s","a b"]`, timeout 10 → rc 0, stdout `a b`, stderr ``, sealed valid, `stdin=""`, `timed_out=false`.
2. `receipt_run` `argv=["cat"]`, `input_text="line1\nline2\n"` → stdout echoes exact, receipt `stdin` equals input_text, sealed.
3. `receipt_run` `argv=["sh","-c","printf out; printf err >&2; exit 7"]` → `returncode=7`, stdout `out`, stderr `err`, timed_out false, sealed valid (nonzero is not an error result).
4. `receipt_run` `argv=["sh","-c","printf %s \"$MY_VAR\""]`, `env={"PATH":"/usr/bin:/bin","MY_VAR":"v1"}` → stdout `v1`; validates env replaces environment (note: no HOME means shell still runs; keep command independent of HOME). `env` is passed verbatim.
**Required expectations:** all fields exact except normalized `started_at`,`duration_ms`,`cwd`; shell not invoked for argv ops; receipt seals valid; result values `hash_sealed=true`, `hash_valid=true`.

### C03 `receipts_run_timeout`
**Fixture:** empty workspace.
**Ops:**
1. `receipt_run` `argv=["sh","-c","sleep 5"]`, `timeout=1`.
**Required expectations:** `value.receipt.returncode=-1`, `timed_out=true`,
`stdout=""`, `stderr="\n[grounded-kernel] TIMEOUT after 1s; output above is partial."`,
`stdin=""`, sealed valid (`hash_sealed=true`,`hash_valid=true`);
duration ~1000 ms normalized `<DURATION>`; process group killed (no lingering
`sleep`; Rust test additionally checks no orphan by timing/pgid).

### C04 `receipts_run_missing_exec`
**Fixture:** empty workspace.
**Ops:**
1. `receipt_run` `argv=["gkh-no-such-binary-xyz","arg"]`.
2. `receipt_run` `argv=["echo|cat"]`.
3. `receipt_run` `argv=["sh","-c","echo hi"]`, `cwd="no-such-dir"`.
**Required expectations:** error results (`error_type="KernelError"`).
Normalized messages:
- `required CLI not found on PATH: 'gkh-no-such-binary-xyz' (<OS_ERROR>). The kernel orchestrates real local CLIs; install it or fix PATH.`
- `required CLI not found on PATH: 'echo|cat' (<OS_ERROR>). The kernel orchestrates real local CLIs; install it or fix PATH. The command contains shell syntax (pipes/redirects/quotes) — k.exec does NOT run a shell. Either pass an argv array (['find', path, '-name', pattern]) or wrap in ['sh', '-c', 'your shell line'].`
- cwd missing: Python `Popen` raises `FileNotFoundError` with filename the missing cwd; normalized `([OS_ERROR])`; prefix/hint exact. (Rust must format Python-like error and treat nonexistent cwd spawn ENOENT as this KernelError.)

### C05 `responses_budget_truncation`
**Fixture:** empty workspace.
**Ops (`response_make`, verb `"demo"`, dbs default session, git_head null):**
Payload with `items` list of 12 strings `"item-N-xxxxxxxxxxxxxxxxxxxxxxxx"`,
`note` 200 `"y"` chars, `nested: {"flag": false, "count": 12}`:
1. budget `40`, receipts `[]`.
2. budget `5000`, receipts `[]`.
3. budget `10`, receipts `[fixed unsealed receipt dict argv=["probe","arg"], cwd="/fixture/cwd", rc0, stdout "ok", started_at "2026-01-01T00:00:00+00:00", duration_ms 5, timed_out false]` → marker floor exceeded even after shrink.
4. budget `60`, payload with two equal-length lists nested (`{"a":["xxxx...","yyyy..."],"b":["zzzz...","wwww..."]}`) → tie keeps first encountered list (`a`), pops last; then other lists/strings.
5. budget `65`, payload with `{"s1": "A"*200, "s2": "B"*200, "truncation_note": "N"*200}` → `truncation_note` is skipped as shrink candidate and overwritten by marker at first pass; `s1`/`s2` half-shrunk; marker string exact.
6. budget `40`, payload with nested dict cards/list of >80-char strings and `truncated: false` already present (overwritten true).
**Required expectations:** exact `payload` mutated content/key order (`truncated` and `truncation_note` appended in that order at end of root dict), `token_estimate` from default-spaced JSON, `truncated` flag from first pass semantics, exact `estimate_method`, exact `response_str` (2-space indent, `\u2014` escaping), `response_repr` including `" truncated"` flag when true. In op 3, marker remains and estimate may exceed budget; if first pass shrinks, truncated true. Op 4 tie-break pins list order. Sealed receipt in provenance invalid? Use unsealed empty sha to avoid seal; or if sealed input has no seal, runner would validate only nonempty; keep sha empty.

### C06 `responses_provenance_validation`
**Fixture:** empty workspace.
**Ops (`provenance_create`):**
1. valid: timestamp `"2026-01-01T00:00:00+00:00"`, commands `[fixed receiptInput]`, dbs `{"atheneum":"/fixture/atheneum.db"}`, git_head `"deadbeef"` → value `provenance.to_dict()` exact key order/values.
2. timestamp `""` → error `KernelError("Provenance requires a non-empty timestamp.")`.
3. timestamp `"x"`, commands `[1]` → error `KernelError("Provenance.commands must be a list of CommandReceipt objects; hand-written provenance is a kernel bug.")`.
4. timestamp `"x"`, commands `[{"not":"receipt"}]` → same commands error (dict lacks required receipt keys so passed verbatim).
5. timestamp `"x"`, commands `[]`, dbs `{}`, git_head null → valid value `{"commands": [], "timestamp": "x", "dbs": {}, "git_head": null}` (key order commands, timestamp, dbs, git_head). Non-list `commands` is rejected by scenario schema before execution and covered by a Rust unit test for Provenance validation instead.

---

## B. Context graph, archive, compile, merge/export

### C07 `context_compile_full_vs_pruned`
**Fixture:** empty workspace.
**Ops:** `context_set_root_invariants(["Never fabricate receipts","Keep edits inside workspace"])`;
`context_open_thread("t-budget","Budget compiler investigation",["Tier 0 invariants are non-negotiable"])`;
`context_add_node` `n1` symbol label `ContextGraph.compile_context` payload `{"file":"context_graph.py","line":590}` (note key order file,line);
`n2` receipt label `pytest tests/test_context_graph.py` payload `{"exit_code":0,"stdout":"OK zzz...(long)"}`;
`n3` decision label `Use L0 cards when Tier 2 exceeds budget` payload `{"reason":"deterministic pruning"}`;
`n4` receipt label `audit pass` payload `{"exit_code":0,"stdout":"wwww...(long)"}`;
`context_add_edge("n3","n1","modifies",1.0)`;
`context_compile(max_tokens=4096)`;
`context_compile(max_tokens=100)`;
`context_export_subthread("t-budget")`;
`context_close_thread("t-budget","Verified budget pruning and archive round-trip",".gkh/archive.db")`;
`context_compile(max_tokens=4096)` (after close, active None → includes all in-memory nodes; tier1 has `No active thread.` + summary card).
**Required expectations:** exact compiled strings for full (L2: `• [kind:id] label` + `  Payload: {"file": "context_graph.py", "line": 590}` with default JSON spaces/key order; payload omitted if empty), pruned (L0 cards with ` [exit:0]` when `exit_code` in payload), and after close; export dict key order/values; summary card exact
`[Thread:t-budget (ARCHIVED)] Budget compiler investigation -> Verified budget pruning and archive round-trip`;
SQLite snapshot `.gkh/archive.db` has both tables with exact columns and rows (invariants/node_ids JSON arrays with default spaces, payload JSON default, status ARCHIVED, closed_at/created_at normalized); `context_export` before close status OPEN/closed_at null; edge weight prefix `1.0` preserved in JSON output.

### C08 `context_archive_rejected_recall_inspect`
**Fixture:** empty workspace.
**Ops:** open thread `t-main` title `Main` add node `m1`; `context_archive_rejected` with subthread
`{"thread_id":"t-rejected","title":"Rejected alternative","invariants":["No silent edits"],"node_ids":["r1"],"nodes":[{"node_id":"r1","kind":"action","label":"Edit tests directly","payload":{"exit_code":1},"created_at":"2026-01-01T00:00:00+00:00"}],"edges":[]}`, reason `"touched protected verification file"`, archive `.gkh/archive.db`;
then `context_recall_thread("t-rejected",".gkh/archive.db")` (not in memory → loads from SQLite; caches thread and node);
`context_inspect_node("r1",".gkh/archive.db")` (after archive_rejected removed from memory; now loaded by recall, still exact projection);
`context_export_subthread("t-rejected")`.
**Required expectations:** SQLite `threads_archive` row `["t-rejected", "<workspace>", ...]` wait session_id is kernel session id `"ws-session"` or scenario session_id; status `REJECTED`, summary `REJECTED: touched protected verification file`, invariants `["No silent edits"]`, node_ids `["r1"]`, closed_at normalized; `thread_nodes_archive` row payload `{"exit_code": 1}`; memory removal/reload behavior matches; export nodes/edges exact; recall thread projection.

### C09 `context_merge_export_roundtrip`
**Fixture:** empty workspace.
**Ops:** set root invariants `["inv1"]`; open parent thread `t-parent` title `Parent`; add `p1` kind `decision` label `parent lead`; open child thread `t-child` title `Child` invariants `["child inv"]`; add child nodes `c1` (kind action label `child lead`, payload `{"k": 1}`), `c2` (kind receipt label `child check`, payload `{"exit_code": 0}`); edge `c1->c2` relation `verifies` weight 2.0; `context_export_subthread("t-parent")` and `context_export_subthread("t-child")`;
then `context_merge_subthread` with a static exported child DAG `tid="t-merged"`, title `"Merged sub"`, status `"RESOLVED"` (or invalid status `"BOGUS"` → defaults RESOLVED case), invariants `["merged inv"]`, node_ids `["m1","m2"]`, nodes m1/m2 with payloads, edges `m1->m2` `subtask_of`, summary `"merged summary"`, created_at/closed_at fixed; `parent_thread_id="t-parent"`; then `context_export_subthread("t-merged")`; compile.
**Required expectations:** merge creates cross-thread edge from child lead (`node_ids[-1]` = m2) to parent lead (`p1`), relation `subtask_of`, weight 1.0, appended after merged edges; parent thread node_ids unchanged (`["p1"]`), merged thread node_ids preserved; merge overwrites same node ids; invalid status falls back RESOLVED (can be separate merge op with `tid="t-status-fallback"`); export includes only edges where both endpoints in thread.node_ids (so cross edge not in child export); compile tier1 summary card for RESOLVED child when active thread is parent? Note merged doesn't change active_thread_id; after opening child, active is t-child; exports don't change active. Sequence active thread is t-child? open parent then open child -> active t-child; merge parent_thread_id explicit t-parent; compile shows active t-child and summary cards for t-parent? t-parent OPEN not listed; t-merged RESOLVED listed. Pin exact compile.

### C10 `context_negative_errors`
**Fixture:** empty workspace.
**Ops:** duplicate `context_add_node` id `n1` → `ValueError('Node with id "n1" already exists')`; add edge missing source → `Source node "missing" does not exist`; missing target (source exists) → `Target node "missing" does not exist`; close unknown thread → `Thread "nope" not found`; recall unknown → `Thread "nope" not found in memory or archive`; inspect unknown → `Node "nope" not found in memory or archive`; export unknown → `Thread "nope" not found`; recall with archive path nonexistent; compile empty graph → exact `[TIER 0...]\n\n[TIER 1...]\nNo active thread.\n\n[TIER 2...]` (confirm exact via oracle).
**Required expectations:** `status:"error"`, `error_type:"ValueError"`, exact messages; compile empty string exact (empty tier0 has header only; tier1 no active; tier2 empty string join yields trailing newline behavior — differential pins).

### C11 `context_kernel_wrappers`
**Fixture:** empty workspace.
**Ops:** `verb_open_thread` t1 title `Kernel wrapper thread` invariants `["i1"]`, budget 400 → Response payload `{thread_id,title,status:"OPEN",invariants}`, empty receipts; add nodes via ContextGraph ops (direct graph shared with kernel) with `payload: {"exit_code":0,"blob":"Z"*600}`; `verb_compile_context(max_tokens=4096,budget=400)`; `verb_close_thread` t1 summary `"done"` (no archive_db_path → default `<cwd>/.gkh/archive.db`) → payload `archived_to` normalized `<TMP>/ws/.gkh/archive.db`, summary_card exact; `verb_recall_thread` t1 (in memory) and unknown `nope` → unknown returns ok Response payload `{available:false, thread_id:"nope", reason:'Thread "nope" not found in memory or archive'}`; `verb_inspect_node` known node; `verb_inspect_node` unknown → error result `ValueError`.
**Required expectations:** wrapper payload key order, response verb names, default archive path, provenance empty commands, sqlite snapshot from default archive, unknown recall vs inspect distinction, budgets.

---

## C. Ledger

### C12 `ledger_hash_contract`
**Fixture:** empty workspace.
**Ops (`ledger_hash_receipt` / `ledger_hash_entry`):**
- receipt dict without sha: `{"argv":["echo","é"],"cwd":"/x","returncode":0,"stdout":"ok","stderr":"","started_at":"2026-01-01T00:00:00+00:00","duration_ms":3,"timed_out":false,"stdin":""}` (canonical hash includes unicode escaped, sorted keys).
- receipt dict with `"sha256":"abc123"` → returns `"abc123"` (even if other fields differ).
- entry dict with fields `session_id,sequence,timestamp,kind,verdict,payload,receipt_hashes,prev_hash` plus `entry_hash:"stale"`, `payload_full:{"huge":true}`, `receipts:[...]` → hash excludes `entry_hash`,`payload_full`,`receipts`, key order irrelevant.
- entry with unicode payload/strings.
**Required expectations:** exact hex strings equal across sides; independent runner recomputation matches; `sha256` precedence exact; exclusion set exact.

### C13 `ledger_append_verify_local_first_digest`
**Fixture:** no atheneum DB (`missing_atheneum.db` absent).
**Ops:** `ledger_hash_receipt` maybe; `ledger_append` session `"conf_session"`, kind `"claim"`, verdict null, payload `{"msg":"hello"}`, receipts `[pinned receiptInput with sha256 empty, started_at fixed, duration_ms 0, argv ["probe"]]`; second `ledger_append` kind `"verdict"`, verdict `"PASS"`, payload `{"msg":"big","data":"q"*20000}` (default JSON > 16,000 chars), receipts `[]`; `ledger_verify("conf_session")`; `ledger_verify("unknown_session")`.
**Required expectations:**
- Both append Responses `ok:true` (payload has no `error`), payload exact `{"available":false,"reason":"no atheneum DB at <TMP>/missing_atheneum.db; ledger is unavailable."}`, `receipts=[]`, token estimate computed over that payload; **journal still written** (local-first).
- Verify Response payload `{"available":true,"session_id":"conf_session","verdict":"PASS","reason":"chain verified successfully","entries":2}`; unknown session payload `{"available":false,"reason":"no atheneum DB at <TMP>/missing_atheneum.db; ledger verify is unavailable."}` (no session_id/verdict).
- Snapshot `ledger_artifacts["conf_session.jsonl"]`: 2 parsed lines with key order `session_id,sequence,timestamp,kind,verdict,payload,receipt_hashes,prev_hash,entry_hash,payload_full,receipts`; entry 0 `sequence:0`, `prev_hash` normalized `<ENTRY_HASH>` (raw `"0"*64` checked by runner diagnostic), entry 1 `sequence:1`; entry 1 stored payload exactly `{"_digest": sha256(default_json(full_payload)), "_bytes": len_chars(default_json(full_payload)), "_journal": "<TMP>/ws/.gkh/ledger/conf_session.jsonl"}`; `_digest`/`_bytes` pinned exact; `receipt_hashes[0]` exact canonical hash of receipt dict; `payload_full` full payload preserved; `receipts` array contains receipt dict.
- Snapshot `ledger_artifacts["receipts/<receipt_hash>.json"]` exists with `default_json(receipt_dict)` content (single line, spaces) and no trailing newline; parsed object equals receipt dict.
- `entry_hash`/`prev_hash` normalized `<ENTRY_HASH>` in normalized result and runner ledger diagnostic confirms chain valid for raw lines (`prev` linkage and entry hashes).
- Append response payload `entry_hash` normalized `<ENTRY_HASH>` (and same placeholder inside that op's `response_str`).

### C14 `ledger_tamper_verify`
**Fixture:** empty workspace, no atheneum DB.
**Ops:** `ledger_append` session `"tamper"` payload `{"msg":"tamper-me","seq":1}`; `ledger_append` payload `{"msg":"second","seq":2}`; `ledger_verify("tamper")` → PASS 2; `verb_write` path `.gkh/ledger/tamper.jsonl`? No — must preserve journal structure; use `verb_patch` path `.gkh/ledger/tamper.jsonl`, target `"\"msg\": \"second\""`, replacement `"\"msg\": \"tampered\""` (string exists in journal line because default_json uses spaces; appears once if first payload differs). `verb_patch` succeeds payload `{path,patched:true,occurrences_found:1}`, receipt unsealed (normalized). Then `ledger_verify("tamper")`.
**Required expectations:** patch writes journal (path containment allows `.gkh`); second verify Response payload `{"available":true,"session_id":"tamper","verdict":"FAIL","reason":"hash mismatch at index 1 (seq 1): tampered data"}`; `ok:true` (no `error` key); snapshot ledger artifacts normalized hashes; runner ledger diagnostic invalid (both sides false) recorded, not a seal failure. Also check response receipts empty.

### C15 `ledger_corrupt_gap_linkage`
**Fixture:** empty workspace, no atheneum DB.
**Setup for crafted journals:** create files via `verb_write` (each returns a Response that is compared too) with static content computed using oracle `_compute_entry_hash` for the base entry; use fixed timestamps (normalized in output but hashes computed by both sides over raw static content consistently because both read same file). Three sessions:
- `corrupt_session`: write `.gkh/ledger/corrupt_session.jsonl` content `"{not-json\n"`; `ledger_verify("corrupt_session")` → FAIL reason `local journal is corrupt: <TMP>/ws/.gkh/ledger/corrupt_session.jsonl: <JSON_ERROR>`.
- `gap_session`: two lines: entry0 valid seq0 prev `"0"*64` entry_hash H0 canonical; entry1 `sequence:2`, any consistent other fields; verify → `sequence gap detected at index 1: expected 1, got 2`.
- `link_session`: entry0 valid seq0 prev zeros entry_hash H0; entry1 seq1 prev_hash `"f"*64` (wrong), other fields valid; verify → `broken prev_hash linkage at index 1 (seq 1)`.
- `hash_session`: entry0 valid seq0; entry1 seq1 prev_hash=H0 but entry_hash `"0"*64`/tampered payload; verify → `hash mismatch at index 1 (seq 1): tampered data`.
**Required expectations:** exact error/reason strings after normalization; response `available:true`, `verdict:"FAIL"`, `ok:true`; crafted journal raw entries are static and identical input; runner seal validation untouched. (Entry hashes H0 must be computed from the exact static line fields using canonical `_compute_entry_hash`, excluding `entry_hash`,`payload_full`,`receipts`; include `entry_hash` in line; note `_fetch_chain` strips `payload_full` only.)

### C16 `ledger_atheneum_stub` **(Phase 2 stretch; absent-DB C13/C14 required for G2)**
**Fixture:** create `<TMP>/atheneum_stub.db` placeholder via `temp_files` (content any text; kernel only checks `.exists()`), session `atheneum_db_rel: "atheneum_stub.db"`; `bin_files.atheneum`: executable Python/shell stub supporting `memory-store <db> key <content> --scope session` (persist content to `<db>.mem` atomically/deterministically) and `memory-get <db> key --scope session` (print JSON `{"items":[{"data":{"content":<stored>}}]}` or items empty; exit 0); write log of calls optional. Stub must use no host state outside `<TMP>` (derive path from db arg). Use `#!/usr/bin/env python3` (system python3).
**Ops:** `ledger_append` twice with pinned small payloads; `ledger_verify("s")`.
**Required expectations:** first append: journal written, atheneum CLI invoked through core receipt (sealed; argv `atheneum memory-store <db> ledger_s <chain-json> --scope session`), success payload `{available:true,session_id:"s",appended:true,sequence:0,entry_hash:<normalized>}`; second fetch from atheneum? `_fetch_chain` checks local journal first (exists) so appends use local journal chain, then store full chain to stub; verify reads local journal first → PASS without invoking atheneum; a separate session with only atheneum memory (journal absent) and stub returning stored chain tests atheneum fetch branch (no journal file) → verify PASS with receipt; if stub returns nonzero for memory-store → append error payload `{available:true,error:"atheneum CLI failed to store ledger",returncode:<n>,stderr_tail:<last300>}`. Mark this case optional; if deferred record gap owner.

---

## D. Kernel verbs

### C17 `verb_read_write_patch_edit_success`
**Fixture:** `workspace_files: {"a.txt": "alpha\nbeta\ngamma\n"}`.
**Ops:**
1. `verb_write` `path:"new.txt"`, content `"one\ntwo"` → payload `{path:"new.txt",written:true,bytes:7,lines:2}`; receipt unsealed `duration_ms` exact 1, `sha256=""`, `prev_sha256=""`, argv `["write","new.txt","--bytes=7","--lines=2"]`, stdout `wrote 7 bytes (2 lines) to new.txt`.
2. `verb_read` `path:"a.txt"` → payload numbered lines `"1: alpha\n2: beta\n3: gamma"`, start 1 end 3 total 3, found/available true/refusal false; unsealed receipt argv `["read","a.txt","--lines=1-3"]`, stdout `read 3 lines (1-3) from a.txt`; response budget 1200 default.
3. `verb_read` `path:"a.txt"`, `start:2`, `end:2`, `budget:50` → numbered `"2: beta"`, receipt lines 2-2; budget may set truncated if content not over; choose budget large enough or assert whatever oracle produces (differential pins).
4. `verb_patch` `path:"a.txt"`, target `"beta"`, replacement `"BETA"` → payload `{path:"a.txt",patched:true,occurrences_found:1}`, receipt unsealed argv `["patch","a.txt"]`, stdout `patched 1 occurrence in a.txt`; file snapshot now `alpha\nBETA\ngamma\n`.
5. `verb_edit` `path:"a.txt"`, search `"BETA\ngamma"`, replace `"BETA\nDELTA"` → payload `{path,patched:true,occurrences_found:1}`, receipt unsealed argv `["edit","a.txt"]`, stdout `edited 1 occurrence in a.txt`; snapshot `alpha\nBETA\nDELTA\n`.
6. `verb_read` `path:"new.txt"` with aliases `start_line:2`, `end_line:2` → line 2 only; `verb_read` with both start/start_line → error `TypeError("k.read() got both 'start' and 'start_line' — pass only one")`. (Can be C18.)
**Required expectations:** exact payload key order, unsealed receipt duration 1/hashes empty (normalizer preserves), workspace snapshots exact bytes/hashes, response provenance dbs only atheneum, git_head null.

### C18 `verb_read_cache_saturation_negative`
**Fixture:** `workspace_files: {"a.txt": "alpha\nbeta\ngamma\n", "big.txt": 120 numbered lines "line-N\n", "conductor/tracks/t1/spec.md": "...", "spec.md": "..."}`.
**Ops:**
1. `verb_read` a.txt lines 1-2 → receipt; snapshot unchanged.
2. `verb_read` a.txt lines 1-2 again → same payload but `cached:true` added/preserved key order (`cached` at end), receipts empty; hot cache hit before re-read.
3. `verb_write` a.txt new content → invalidates hot cache; `verb_read` a.txt → noncached fresh payload new content.
4. Read same span `big.txt` 1-100 three+ times → first 2 include receipt; 3rd count>=3 returns refusal payload with `warning:"HARNESS_READ_SATURATION_LIMIT"`, `available:false, refusal:true, reason:"already read 3 times this generation — use the content you have (turn 1)"`, `path:"big.txt"`, `lines:[1,100]`, `read_count:3`, `first_read_turn:1`, `excerpt_head` first 400 chars, `guidance` exact, empty receipts; 4th read_count 4. Note quantized 50-line bucket: lines 1-100 and e.g. 10-90 share bucket `big.txt:0-100`; test another span 151-160 separate bucket not saturated.
5. `verb_read` missing `does-not-exist.txt` → payload `{path:"does-not-exist.txt",found:false,error:"file not found: does-not-exist.txt"}` (no available/refusal), ok false, empty receipts; repeat 3 times → note count increments even missing; at 3rd saturation path fires with excerpt "" (seed bucket) — differential pins.
6. `verb_read` `spec.md` 4 times (exempt) → always normal, never saturation; `conductor/tracks/t1/spec.md` exempt.
7. Fill hot cache with 9 distinct file/range reads to verify LRU max 8 evicts oldest (first re-read not cached, later one cached); write invalidation keyed by `str(path)` or `target.name` (e.g. write `"sub/a.txt"` invalidates reads keyed `"a.txt"` because key[0]==target.name? code key[0] == str(path) or target.name; test).
**Required expectations:** exact cached/refusal/missing payloads, receipts empty/present patterns, hot cache LRU semantics, count quantization, `_read_first_turn` always 1 (no `_current_turn` set).

### C19 `verb_write_patch_edit_negative_containment`
**Fixture:** `workspace_files: {"keep.txt": "x\n"}`, `temp_files: {"outside.txt": "outside\n"}`, `symlinks: {"escape": "../outside.txt", "inside_link": "keep.txt"}`.
**Ops:**
1. `verb_write` `path:"../outside.txt"`, content `"pwn"` → payload `{path:"../outside.txt",written:false,error:"refused: '../outside.txt' resolves outside the workspace (<TMP>/ws). write() only creates/modifies files inside the current workspace."}`; outside file snapshot unchanged `outside\n`.
2. `verb_write` absolute path `/tmp/gkh-phase2-outside-probe`? Avoid host /tmp writes; use path `"<workspace>/../outside.txt"`? Scenario static can't include <TMP>; use relative `../outside.txt` and `escape` symlink. `verb_write` `"escape"` content `"pwn"` → resolved symlink points outside? Wait `resolve(strict=False)` on symlink `escape` -> target `../outside.txt` outside workspace -> refused; payload error `'escape' resolves outside...`; outside unchanged.
3. `verb_write` `"inside_link"` content `"new"` → resolves to workspace/keep.txt inside → allowed; write follows symlink? `Path.write_text` on symlink writes target keep.txt; payload written true; snapshot keep.txt `new` (symlink snapshot stays link).
4. `verb_write` `"keep.txt"` content `"nope"` overwrite false → error `file exists and overwrite=False: keep.txt`; unchanged.
5. `verb_write` `"sub/dir/new.txt"` creates parent dirs; snapshot includes it.
6. `verb_patch` path `"path"` target `"a"` replacement `"b"` → placeholder error exact; also `"FILE"` / `"<path>"` case-insensitive placeholder.
7. `verb_patch` path `"keep.txt"` target `""` → empty target error exact (long message).
8. `verb_patch` path `"keep.txt"` target `"nope"` replacement `""` → `target string not found in keep.txt.` no hint; target `"line2\n"` when file has `"line1\nline2\nline3"`? hint path include `Did you mean near line N: ...`.
9. `verb_patch` missing file `"missing.txt"` → `file not found: missing.txt`.
10. `verb_patch` `"escape"` target `"outside"` replacement `"x"` → containment error with `patch() only modifies files inside the current workspace.`
11. `verb_edit` `path:"keep.txt"`, `search:"   "` → `refused: search string is empty. edit() requires non-empty search text.`
12. `verb_edit` `"missing.txt"` search `"x"` → `file not found: missing.txt`; `verb_edit` `"escape"` search `"x"` → also `file not found: escape` (containment None collapses to file-not-found).
13. `verb_write` `"keep.txt/child"`? OSError path text may vary; skip OS error branches (D-05).
**Required expectations:** exact error payloads/messages, no outside writes, symlink resolution behavior, parent creation, receipts empty on refusals/payload errors.

### C20 `verb_patch_edit_fuzzy_hints`
**Fixture:** `workspace_files: {"f.py": "def alpha():\n    return 1\n\ndef beta():\n    x = 2\n    return x\n"}`.
**Ops:**
1. `verb_edit` path `f.py`, search with differing indentation/blank lines:
   `search:"def beta():\n  x = 2\n  return x"` (2-space lines, no trailing newline), replace `"def beta():\n    x = 3\n    return x"` → whitespace-normalized window matches; matched span includes original trailing newline; since search doesn't end newline and replacement doesn't end newline, replacement gets trailing `"\n"` appended before replace; file becomes valid with blank line preserved? Assert snapshot exact via oracle.
2. `verb_edit` search with unmatched line → error `target string not found in f.py. Found near line N: <stripped>. Use k.read('f.py') to inspect lines.` (hint uses either containment first line in line or line.strip() in first_line).
3. `verb_edit` uses `target`/`replacement` aliases when `search`/`replace` omitted or empty; `replace` empty falls back to `replacement`; exact.
4. `verb_patch` target multiple occurrences e.g. `"    return x"` twice → `occurrences_found:2` but replacement only first (`text.replace(target,replacement,1)`); snapshot confirms.
5. `verb_patch` missing target where first stripped target line is substring of some file line → hint ` Did you mean near line N: <line.strip()>?` (note period before space? exact `target string not found in f.py. Did you mean near line 2: return 1?`).
**Required expectations:** fuzzy matching exact, newline preservation rule, alias/fallback semantics, occurrences counting, hint strings, file bytes.

### C21 `verb_exec_string_array_timeout_tail`
**Fixture:** empty workspace.
**Ops:**
1. `verb_exec` `cmd:"printf hi"` → payload `command:"printf hi", returncode:0, timed_out:false, stdout:"hi", stderr:""`; receipt argv `["bash","-c","printf hi"]` sealed; cwd workspace.
2. `verb_exec` `cmd:["printf","%s","a b"]` → payload `command:"printf a b"` (join with spaces!), stdout `a b`; receipt argv exact array no shell.
3. `verb_exec` `cmd:"printf out; printf err >&2; exit 3"` → payload rc 3, stdout out, stderr err, no error key, ok true; receipt rc 3.
4. `verb_exec` `cmd:["sh","-c","sleep 5"]`, `timeout:1` → payload rc -1, timed_out true, stdout "", stderr tail is TIMEOUT marker (≤2000 chars no elision prefix? marker length <2000 → exact `\n[grounded-kernel] TIMEOUT after 1s; output above is partial.`), receipt timed_out true sealed.
5. `verb_exec` `cmd:["sh","-c","i=0; while [ $i -lt 2050 ]; do printf 0; i=$((i+1)); done"]`? POSIX sh arithmetic loop works but slow; use `python3 -c 'print("0"*2050, end="")'` but python3 availability/version; use `head -c 2050 /dev/zero | tr '\\0' '0'` maybe tr; simpler `printf '%*s' 2050 '' | tr ' ' '0'` using tr (coreutils) available; or shell `printf '%02050d' 0` prints 2050 chars? `%02050d` width 2050 yes POSIX printf supports width; use `cmd:"printf '%02050d' 0"` via bash -c. stdout length 2050 → `_tail`: `[...50 chars elided...]\n` + last 2000 zeros; stdout prefix exact; stderr "". Check `stdout_tail`? exec payload only; verify prefix.
6. `verb_exec` missing executable `cmd:["gkh-no-such-exec"]` → error result `KernelError` required CLI message; no shell hint.
7. `verb_exec` budget e.g. `cmd:"printf hi"`, budget 1 → payload truncated true/truncation_note appended (budget check applied in make_response after tail); pin exact from oracle.
**Required expectations:** payload key order, command join, sealed receipts normalized, timeout marker, tail elision arithmetic, no error on nonzero, missing executable error, budget truncation.

### C22 `verb_search_hits_misses_saturation`
**Fixture:** workspace files:
- `src/hit.py`: `"ALPHA = 1\nneedle_here = 'ALPHA'\n"`
- `src/other.py`: `"nothing = 2\n"`
- `tests/test_hit.py`: `"needle_here\n"`
- `ignored.txt`: `"needle_here\n"` (not included by --include)
- `doc.md`: `"needle_here doc\n"`
**Ops:**
1. `verb_search` pattern `"needle_here"` path `"."` default include_tests false → matches include `src/hit.py` and `doc.md`, excludes `tests/` and `ignored.txt`; payload `{pattern,found:true,match_count,matches}` lines grep format (`src/hit.py:2:needle_here = 'ALPHA'` etc order grep sorted by directory traversal? GNU/BSD grep recursive order may differ; fixture with one clear match in subdir? Both sides same grep same host, parity compares identical; expectations assert includes src/hit.py & doc.md only, not tests/ignored). Receipt sealed argv exact listed in PARITY_CONTRACT.
2. same pattern path `"tests"` include_tests false → matches `tests/test_hit.py` (because search_target != "." no --exclude-dir=tests added; tests dir explicitly target).
3. same pattern include_tests true path `"."` → includes tests/test_hit.py and src/doc.
4. search `"no_such_symbol_xyz"` → grep rc 1, payload `{pattern,found:false,match_count:0,matches:[],guidance:"no matches in the repo. If the question asks about this feature, the honest answer is UNKNOWN."}`, receipt sealed rc 1.
5. same `pattern::path` 3rd+ call → saturation payload `{warning:"HARNESS_SEARCH_SATURATION_LIMIT", pattern, path, inspections, guidance:<exact with repr(pattern)>}`, empty receipts, no found. Count is per exact `f"{pattern}::{path}"` (different path buckets independent).
6. `context_lines:1` with pattern `"ALPHA"` path `"src"` → grep `-C 1` output lines include `-`/`:` context markers; matches list preserves grep lines (filter nonempty) and payload; receipt argv includes `-C 1` before `-m 50`.
7. pattern with regex metacharacters e.g. `"needle_here = 'ALPHA'"` accepted `-E`.
**Required expectations:** exact payloads/receipts sealed, include/exclude args/order, saturation threshold/counter semantics, zero-match guidance, no `error`.

### C23 `verb_status_contract`
**Fixture:** git fixture with `workspace_files: {"README.md": "# demo\n"}` committed via `git.init=true`.
**Ops:** `verb_status(budget=400)`.
**Required expectations:** payload key order exactly
`project:"ws", cwd:"<TMP>/ws", git_head:<40-hex deterministic commit>, database:null, atheneum_database:"<TMP>/missing_atheneum.db", verbs_available:[65 names in exact order from PARITY_CONTRACT §5.5], plugins:{13 sorted entries with exact `name — purpose` strings}`;
`response_ok:true`, `token_estimate` pinned via default JSON (large payload maybe >? budget 400 likely truncation? Check actual oracle: status payload token estimate likely ~800? Phase0 status? If >400 it truncates! `verb_status` default budget 400; Python `make_response` enforces budget by shrinking longest list (`verbs_available` 65 items) and long strings >80 (plugin listing entries maybe >80) until <=400; if budget too small marker may remain. This is a great budget test; expectations: exact oracle behavior, e.g. with budget 5000 full payload no truncation, with default 400 truncated with lists popped and `truncated:true` marker; include two ops budget 400 and budget 5000, pin full list and truncation result). Receipts empty, provenance commands [], dbs only atheneum, git_head same commit. `workspace_git_head` snapshot same.
**Note:** ensure fixture `git` commit succeeds with no extra files; git commit hash is deterministic from fixture metadata; if truncation reduces `plugins` strings etc differential pins.

### C24 `verb_read_budget_truncation`
**Fixture:** `workspace_files: {"long.txt": 100 lines `"line-N-" + "x"*40\n"`}`.
**Ops:** `verb_read` path long.txt budget 60; budget 5; budget 1200.
**Required expectations:** budget 60/5 trigger list/string shrinking (`content` is a single string >80 → halves repeatedly), `truncated:true`, marker appended, `token_estimate` final, `response_str`/`repr`; budget 1200 no truncation. Also verify file content not mutated on disk (snapshot). Note receipt unsealed preserved; budget truncation does not remove receipt.

### C25 `verb_audit_pass_claims`
**Fixture:** non-git workspace:
- `pyproject.toml`: `[project]\nname = "demo"\nversion = "0.0.0"\n` (triggers uv branch; contains no banned markers — check "temporary"/"placeholder" not present)
- `app.py`: `"def add(a, b):\n    return a + b\n"`
- `tests/test_app.py`: `"from app import add\nassert add(1, 2) == 3\n"`
- `bin_files.uv`: executable shell:
  ```sh
  #!/bin/sh
  printf 'audit=%s llm=%s\n' "${GKH_IN_AUDIT-unset}" "${GKH_LLM_MODEL-unset}"
  printf '1 passed\n'
  exit 0
  ```
**Ops:** `verb_audit_deliverables` path `"."`, claims `[{"command":"printf gkh-claim-ok","expected_substring":"gkh-claim-ok"}]`, scan_scope `"repo"` (or default diff non-git scans all same; use repo explicit) budget 1200.
**Required expectations:** Response verb `audit_deliverables`; payload key order: `path:<TMP>/ws`, `verdict:"PASS"`, `verdict_tiers`, `checks` with `banned_scan` status PASS/language python/files_scanned 2/hits []/policy_source, `test_reexecution` status PASS argv `["uv","run","pytest","tests/","-q"]` returncode 0 timed_out false env_scrubbed true result_line `"1 passed"` stdout_tail includes `audit=1 llm=unset` + `1 passed` (proving GKH_IN_AUDIT=1 and LLM env scrubbed) stderr_tail "" output_truncated false raw_output, `claims` status PASS results entry command/expected_substring/status PASS/returncode 0/timed_out false/stdout_tail `gkh-claim-ok`/stderr_tail ""/raw_output; `failures:[]`; `env_scrubbed:true`; `note` exact. Receipts: one sealed uv receipt + one sealed `sh -c printf gkh-claim-ok` receipt (no git receipts non-git); argv/cwd/stdout exact normalized. Note claim command executes with session env (no GKH_IN_AUDIT); if printed, stub only uv prints.

### C26 `verb_audit_banned_fail_and_diff_scope`
**Fixture A (repo scope, non-git):** `app.py` lines:
```
import os
# TODO: remove temporary hack
placeholder_value = 1
```
(contains markers TODO, temporary, placeholder, maybe `hack` lowercase not in MARKER_PATTERNS except via `# TODO` marker set no lowercase `hack`; FIXME/TODO/HACK case sensitive list only includes `HACK` exact uppercase and lowercase `fixme`; compute hits per oracle order: line2 has `TODO`? MARKER order: `todo!` no, `unimplemented!` no, `fixme` no, `FIXME` no, `TODO` yes, `HACK` no, `XXX` no, `for now` no, `placeholder` no, `temporary` yes → hits TODO then temporary; line3 placeholder hit. Note substring check case-sensitive as listed; `# TODO` matches `TODO`.)
`no_build` no Cargo/pyproject → test INCONCLUSIVE. `claims` omitted/null.
Ops: `verb_audit_deliverables` path `"."`, scan_scope `"repo"`, budget 1200.
**Expected:** banned_scan FAIL with hits list order file traversal sorted (`app.py` first), hit dicts `{file:"app.py",line:2,pattern:"TODO",text:"# TODO: remove temporary hack"}` then temporary then placeholder line3; test_reexecution INCONCLUSIVE with note `no Cargo.toml or pyproject.toml in <TMP>/ws; no recognized build system — tests were NOT re-executed. No success is claimed.`, env_scrubbed true; no `claims` key in checks (claims omitted); verdict FAIL; failures `["banned pattern 'TODO' at app.py:2", "banned pattern 'temporary' at app.py:2", "banned pattern 'placeholder' at app.py:3"]`; checks key order banned_scan,test_reexecution.

**Fixture B (diff scope, git):** git fixture with committed `committed_clean.py` (clean) and committed `committed_dirty.py` containing `# FIXME` **already committed unchanged**; plus `clean_new.py` clean untracked; run audit default scan_scope diff before modifications → changed files = untracked `clean_new.py` only → scan PASS files_scanned 1 (committed dirty skipped); then `verb_write` modifies `committed_clean.py` adding `# TODO` → audit diff → changed = modified committed_clean.py + untracked clean_new.py; hits only committed_clean.py TODO; banned_scan FAIL files_scanned 2; test INCONCLUSIVE (no build); verdict FAIL. Git changed receipts sealed (`git rev-parse --is-inside-work-tree`, `git diff --name-only HEAD`, `git ls-files --others --exclude-standard`) in provenance; paths/results normalized; snapshot.
**Required expectations:** exact hits/files_scanned/notes/failures/receipts; diff scope excludes unchanged committed dirty file.

### C27 `verb_audit_test_fail_claims`
**Fixture:** non-git workspace with `pyproject.toml`, clean `app.py`; `bin_files.uv`:
```sh
#!/bin/sh
printf 'FAIL: test_a\n'
printf '1 failed\n'
exit 1
```
**Ops:** `verb_audit_deliverables` path `"."`, claims `[{"command":"printf ok","expected_substring":"ok"},{"command":"printf actual","expected_substring":"missing"}]`, `scan_scope:"repo"`, budget 1200.
**Required expectations:** banned_scan PASS; test_reexecution FAIL argv uv..., returncode 1, result_line `"1 failed"`, stdout_tail two lines, stderr_tail ""; claims status FAIL results[0] PASS, results[1] FAIL `{command:"printf actual",expected_substring:"missing",status:"FAIL",returncode:0,timed_out:false,stdout_tail:"actual",stderr_tail:"",raw_output:"full output in provenance.commands",note:"expected substring not found in the re-executed output; the actual output is recorded here and in provenance.commands. "}` (no trailing space; exact from oracle); verdict FAIL; failures `["uv run pytest tests/ -q failed (rc=1): 1 failed", "claim failed: 'printf actual' did not produce 'missing'"]`; receipts 3 sealed (uv + 2 sh); `response.payload.checks.claims` order preserved.

### C28 `verb_audit_inconclusive_and_validation`
**Fixture:** non-git workspace with `clean.py` `"x = 1\n"` only (no build/manifest source? Python source exists so scan PASS; no Cargo/pyproject → test INCONCLUSIVE); and a plain file `not_a_dir.txt`.
**Ops:**
1. audit path `"."` → banned PASS files_scanned 1; test INCONCLUSIVE note; verdict INCONCLUSIVE; failures []; env_scrubbed true; no claims key; receipts empty (no git? non-git `_git_changed_files` calls git rev-parse gets receipt! In non-git, `_git_changed_files` appends r_check receipt sealed `git rev-parse --is-inside-work-tree` with rc 128; so receipts one sealed; pin).
2. audit path `"not_a_dir.txt"` → error `KernelError("audit target is not a directory: <TMP>/ws/not_a_dir.txt")` (root resolved).
3. audit path `"."`, `scan_scope:"bogus"` → error `KernelError("invalid scan_scope: 'bogus'; must be 'diff' or 'repo'")`.
4. audit path `"."`, claims `[{"command":1,"expected_substring":"x"}]`? Schema forbids command integer; skipped at schema validation. (Claims invalid shape covered by Rust unit test using Python repr expectations from audit.py; not scenario.)
**Required expectations:** exact INCONCLUSIVE payload, error messages/resolved paths, receipt sealed `git rev-parse` rc 128 stderr? non-git stderr `fatal: not a git repository...` captured in provenance; snapshot unchanged.

---

## E. Plugin bridge parity

### C29 `plugin_listing_manifest_parity`
**Fixture:** empty workspace.
**Ops:**
1. `verb_status(budget=5000)` → plugins listing 13 entries includes `atheneum — ...` etc; no sidecar needed.
2. `verb_list_plugins(budget=5000)` → payload `{plugins: listing, count:13}`; pin `token_estimate` (exact core estimate for full listing; differential).
3. `plugin_manifest("gitops")`, `plugin_manifest("repomap")`, `plugin_manifest("ci")` → loaded true, quarantined false, `registry_purpose`/`registry_verbs` equal module `manifest()`/`VERBS` (no drift), `manifest` keys `{name,purpose}` in module order, `verbs` exact usage lines; `repr` `<PluginHandle gitops (loaded)>`? Note Python PluginHandle repr `"<PluginHandle %s (%s)>" % (name, state)`; when loaded state "loaded"; Rust plugin_manifest value includes this exact repr; differential pins.
4. `verb_status(budget=5000)` after manifest → listing unchanged (no quarantine).
5. `plugin_manifest("no_such_plugin")` → error `UnknownVerbError` message exact with sorted registered plugins.
**Required expectations:** sidecar lazy not needed for status/list; manifest fields exact; unknown plugin error exact; listing/discovery token size pinned in report measurement.

### C30 `plugin_gitops_parity`
**Fixture:** git fixture with `workspace_files: {"a.txt": "alpha\n", "src/x.py": "x = 1\n"}`, commit initial message `"initial fixture"`.
**Ops:**
1. `plugin_invoke` plugin `"gitops"`, verb `"git_log"`, args `{"path": ".", "limit": 5}` → Response verb `gitops.git_log`; payload `{available:true,path:"<TMP>/ws",limit:5,log:"<short-hash> initial fixture\n"}` (git oneline includes abbreviated 7? commit hash deterministic; both sides same); receipts one sealed broker receipt argv `["git","log","-n5","--oneline"]`, cwd `<TMP>/ws`.
2. `plugin_invoke` `git_status` args `{"path":"."}` → payload `{available:true,path:"<TMP>/ws",status:"## main\n"}`? git status --porcelain -b first line `## main` maybe no commits ahead; line trailing newline; git init branch main and commit -> `## main\n`; exact via oracle. Receipt argv `["git","status","--porcelain","-b"]`.
3. `plugin_invoke` `git_diff` args `{"path":"."}` → payload `{available:true,path:"<TMP>/ws",staged:false,diff:""}`; receipt argv `["git","diff"]`.
4. `verb_write` `"a.txt"` content `"alpha\nbeta\n"` (kernel unsealed receipt) → then `git_status` shows ` M a.txt`; `git_diff` shows diff with deterministic index hashes; `plugin_invoke` `git_diff` `{"path":".","staged":true}` staged true diff "".
5. `plugin_invoke` `git_log` args `{"path":"src","limit":1}` → payload path `<TMP>/ws/src`, log same commit; cwd receipt `<TMP>/ws/src`.
**Required expectations:** plugin payloads/responses/receipts exact, sealed receipts valid with argv/cwd, Rust make_response budget/provenance (dbs only atheneum, git_head initial commit), response_repr/str; no direct subprocess outside broker; sidecar spawned once across calls (bridge test asserts).

### C31 `plugin_gitops_negative_budget_errors`
**Fixture:** non-git workspace with `workspace_files: {"a.txt": "x\n"}`; plus git fixture? Use non-git for negative; budget truncation can use long error or fixture? For truncation need string >80: non-git git_log stderr `fatal: not a git repository (or any of the parent directories): .git\n` length ~70? Count: maybe 69 <80. Use git fixture? Simpler add second scenario fixture? One scenario one fixture. Use git fixture with a commit message long >120 chars so `git_log` output >80; combine:
**Fixture:** git fixture commit message `"initial " + "m"*140`; file a.txt.
**Ops:**
1. `plugin_invoke` `"no_such_plugin"`, verb `"x"` → error `UnknownVerbError` exact unknown plugin message (Rust core rejects before sidecar).
2. `plugin_invoke` `"gitops"`, verb `"no_such_verb"` → error `UnknownVerbError` exact `Unknown verb 'no_such_verb' on plugin 'gitops'.\nValid plugin verbs:\n  git_status: ...\n  git_diff: ...\n  git_log: ...\n  git_commit: ...` (usage lines from module VERBS in insertion order; namespaced handle message).
3. `plugin_invoke` `"gitops"`, verb `"git_log"`, args `{"path":".","limit":1}`, `budget: 20` → Response payload truncated through core `make_response` (long log string >80 halved; marker appended; `truncated:true`, `token_estimate`), proving plugin output uses core budget; receipt sealed.
4. `plugin_invoke` `"gitops"`, verb `"git_diff"`, args `{"path":"missing-dir"}`? `Path("missing-dir").resolve()` cwd nonexistent → broker invalid cwd → KernelError → plugin quarantined; this is Rust stricter? Python oracle: plugin `git_diff` calls ctx.run git diff cwd nonexistent -> Python run_command Popen FileNotFoundError -> KernelError message with missing cwd; PluginHandle catches quarantines reason `... raised KernelError: required CLI not found on PATH: 'git' ([Errno 2] No such file or directory: '<TMP>/ws/missing-dir')...`; Rust broker invalid_cwd message differs -> divergence not in parity. Do **not** include in parity scenario; Rust bridge integration test covers policy denial/quarantine (see README). Instead negative available false: create workspace non-git? Can't both git fixture and non-git; git subdir `src` is inside git repo so git finds parent repo (not non-git). Could invoke gitops git_log path to an existing directory inside workspace that is outside git? Git repo at ws root; all subdirs inside. Use a `.git` file? skip available false here; C30/C31 enough. Include `plugin_invoke` gitops git_status path `"src"` existing dir → works. Negative non-git available false covered by C34 or unit test. Let's put in C34 fixture non-git plugin gitops git_log.
**Required expectations:** unknown plugin/verb messages exact; budget truncation through core exact; quarantines/policy denials not in parity scenarios (Rust bridge tests).

### C32 `plugin_repomap_map_repo`
**Fixture:** non-git? map_repo runs git commands; git fixture preferable to test git state. Fixture git repo with:
`workspace_files: {"pyproject.toml":"[project]\nname = \"demo\"\nversion = \"0.0.0\"\n", "src/app.py":"def add(a, b):\n    return a + b\n", "tests/test_app.py":"from app import add\nassert add(1, 2) == 3\n", "README.md":"# Demo\n"}` and maybe `conductor/tracks/t1/metadata.json` `{"status":"READY"}` to test conductor counts; git commit initial.
**Ops:** `plugin_invoke` `"repomap"`, `"map_repo"`, args `{"path": "."}` budget 800.
**Required expectations:** Response verb `repomap.map_repo`; payload key order: `path:"<TMP>/ws"`, `exists:true`, `languages:[{"lang":"Python","share":0.75}?]` compute: files under workspace walked ignoring .git/.gkh? `.gkh` starts dot so ignored; ext map .py=Python (2 files: src/app.py, tests/test_app.py), .md not in map, .toml not in map, metadata .json not in map → total 2 Python share 1.0. Wait fixture only py files count => [{"lang":"Python","share":1.0}]. Add e.g. `script.sh` to get 3 files Python share 0.6667, Shell 0.3333 (round 4 decimals; floating 0.6667/0.3333 serde prints same? Python repr 0.6667; Rust ryu 0.6667 yes). Choose counts 3 py + 1 sh = 4 files Python 0.75 Shell 0.25 exact binary fractions to avoid float risk! Add `ship.sh`; total py files 3 (add `src/util.py`) -> 3/4=0.75, sh 1/4=0.25; language order most_common ties? Python 3, Shell 1. Good.
`manifests:{"python":"pyproject.toml"}`, `build_cmd:"pip install -e ."`, `test_cmd:"python -m unittest discover -s tests"`? tests/test_app.py content contains no `import pytest` and no `unittest` so pytest_files 0 unittest 0 → uses_pytest false → test_cmd `python -m unittest discover -s tests`; verify_cmd same; `kernel_patterns_suggested:null`; `src_dirs:["src"]`, `test_dirs:["tests"]`, `entry_points:[]` (files are app.py not main.py, no src/main.rs etc), `code_index:{"magellan_db":null,"present":false}`, `git:{"head":<commit>,"branch":"main","dirty":false}`, `conductor:{"tracks":1,"ready":1}` if track dir; receipts 3 sealed git commands argv `["git","-C","<TMP>/ws","rev-parse","HEAD"]`, `... --abbrev-ref HEAD`, `... status --porcelain`; cwd for these commands? ctx.run no cwd → kernel cwd workspace; receipt cwd `<TMP>/ws`; payload path <TMP>/ws.
**Required expectations:** exact payload/receipts/response, git head pinned deterministic, language share floats formatted identical, conductor counts.

### C33 `plugin_ci_pass_fail_logs`
**Fixture:** non-git workspace `workspace_files: {"pyproject.toml":"[project]\nname = \"demo\"\n"}`.
**Ops:**
1. `plugin_invoke` `"ci"`, `"ci"`, args `{"verify_cmd": "printf 'Ran 2 tests in 0.001s\\nOK\\n'"}` (omit path → sidecar `ctx._kernel._cwd` = workspace) budget 600 → Response verb `ci.ci`; payload `available:true, verdict:"pass", path:"<TMP>/ws", verify_cmd:<cmd>, total_tests:2, passed_tests:2, failed_tests:0, duration_s:0.001, failure_signatures:[], log_path:"<TMP>/home/.gkh/logs/ci_ws_<EPOCH_MS>.log"`; receipt sealed broker argv `["bash","-c",cmd]`, cwd workspace; `home_files` contains one log under `.gkh/logs/ci_ws_<EPOCH_MS>.log` with text `CMD: <cmd>\nRETURNCODE: 0\n--- STDOUT ---\nRan 2 tests in 0.001s\nOK\n\n--- STDERR ---\n\n` (note build concatenation `f"{res.stdout}\n{res.stderr}\n"` after headers; verify oracle).
2. `plugin_invoke` `"ci"`, `"ci"`, args `{"path": ".", "verify_cmd": "printf 'FAIL: test_a\\nRan 2 tests in 0.002s\\nFAILED (failures=1)\\n'; exit 1"}` budget 600 → payload `available:true, verdict:"fail", path:"<TMP>/ws", verify_cmd, total_tests:2, passed_tests:1, failed_tests:1, duration_s:0.002, failure_signatures:["FAIL: test_a"], log_path:"<TMP>/home/.gkh/logs/ci_ws_<EPOCH_MS>.log"` (second log; two home files with distinct normalized keys? Both keys normalize to same `ci_ws_<EPOCH_MS>.log` if same epoch millisecond! Collision risk: two ci calls could occur in different ms (usually) but could same ms causing normalized map key collision / overwritten? Raw result has distinct paths if ms differs; if same ms, second `write_text` overwrites same file (same filename) and map only one file; nondeterminism! Avoid two ci calls in same scenario or ensure different repo basename via `path` different subdir? Path resolved repo name p.name; create subdir `subA` and `subB`? ci verifies `p = Path(path).resolve()`; verify_cmd independent; use path `"a"` and `"b"` dirs with same log names `ci_a_...log`, `ci_b_...log`, deterministic distinct keys; default path None call uses ws repo name `ci_ws...`; three different basenames. Use path `"pkg_a"` and `"pkg_b"` directories fixture; both under workspace; ci writes log names `ci_pkg_a_<EPOCH_MS>.log`, `ci_pkg_b_...`; deterministic separate. Or just one pass and one fail with different paths. Do that. For fail call `path: "failpkg"` fixture dir exists (workspace_dirs ["failpkg"]) with no files; p.name failpkg; payload path `<TMP>/ws/failpkg`; receipt cwd `<TMP>/ws/failpkg`; log name `ci_failpkg_...`. Good.
**Required expectations:** exact payloads, receipts sealed, log filenames normalized epoch and content exact in `home_files`, log write direct plugin side effect under isolated HOME, verify_cmd bash execution via broker, no ledger/context side effect.

### C34 `plugin_errors_and_isolation`
**Fixture:** non-git workspace `workspace_files:{"a.txt":"x\n"}`.
**Ops:**
1. `plugin_invoke` `"gitops"`, `"git_log"`, args `{"path":".","limit":2}` budget 400 → payload `{available:false, path:"<TMP>/ws", limit:2, log:"", error:"fatal: not a git repository (or any of the parent directories): .git\n"}` (stderr exact; verify oracle on host git; GIT_CEILING prevents parent repo); ok false; receipt sealed rc 128 argv `["git","log","-n2","--oneline"]`, cwd workspace, stdout "", stderr fatal.
2. `plugin_invoke` `"repomap"`, `"map_repo"`, args `{"path":"does-not-exist"}` budget 800 → payload `{path:"<TMP>/ws/does-not-exist", exists:false, available:false, reason:"Path '<TMP>/ws/does-not-exist' does not exist"}`; receipts empty (no git commands).
3. `plugin_invoke` `"gitops"`, `"git_status"`, args `{"path":"../outside"}`? Outside policy divergence; do not include. Instead plugin_manifest unknown plugin again? Already C29. Use `plugin_invoke` `"gitops"`, `"git_status"`, budget 1 on non-git: payload long error? error fatal ~78 chars >80? maybe not. Skip.
4. `verb_status` listing still all 13 non-quarantined (no plugin errors triggered); home has no `.gkh` logs.
**Required expectations:** negative plugin output payload/error (honest available false), sealed receipt normalized, wrapper response ok false; sidecar can read workspace path resolution relative cwd; no host side effects.

### C35 `full_vertical_slice_mixed`
**Fixture:** git repo with `pyproject.toml`, `src/app.py` (`"def add(a, b):\n    return a + b\n"`), `tests/test_app.py`, `README.md`; git commit initial. `bin_files.uv` deterministic pass stub (`printf 'audit=1\n1 passed\n'`? For audit stub prints whatever; for ci use explicit verify_cmd not uv).
**Ops (single persistent session):**
1. `verb_read` `"src/app.py"`; `verb_write` `"notes.txt"` `"note\n"`; `verb_patch` `"src/app.py"` target `"return a + b"` replacement `"return a + b + 0"`; `verb_edit` `"notes.txt"` search `"note"` replace `"NOTE"`; `verb_exec` `"printf hi"`; `verb_search` `"NOTE"`; `verb_status(budget=5000)`.
2. Context: `context_set_root_invariants(["keep receipts"])`; `verb_open_thread` `t1`; `context_add_node` n1 payload `{"exit_code":0}`; `context_compile(max_tokens=288)`; `verb_close_thread` t1 `"done"` (archive default); `context_recall_thread` `"t1"` (in memory) ; `verb_compile_context(max_tokens=288)`.
3. Ledger: `ledger_append` session `"ws-session"`, kind `"verdict"`, verdict `"PASS"`, payload `{"task":"mixed","n":1}`, receipts `[]`; `ledger_verify("ws-session")`.
4. Plugins: `plugin_manifest("repomap")`; `plugin_invoke` `"repomap"` `"map_repo"` `{"path":"."}`; `plugin_invoke` `"gitops"` `"git_status"` `{}`; `plugin_invoke` `"ci"` `"ci"` `{"verify_cmd":"printf 'Ran 1 test in 0.001s\\nOK\\n'"}` path omitted.
5. `verb_audit_deliverables` path `"."`, `scan_scope:"diff"`, claims `[{"command":"test -f notes.txt && printf present","expected_substring":"present"}]`, budget 1200 (pyproject + stub uv → test PASS; changed files include notes.txt, src/app.py, also? `.gkh` files excluded by Python filter dot parts, `notes.txt` not source; src/app.py modified .py changed and clean? contains no banned; banned scan PASS files_scanned 1 (src/app.py), test PASS via uv stub, claims PASS, verdict PASS).
**Required expectations:** all outputs normalized equal, final workspace snapshot hashes/paths, sqlite archive rows, ledger journal artifact + verify PASS, sidecar loaded/shutdown cleanly, sealed receipts valid; this is the G2 end-to-end smoke.

---

## F. Coverage map

| Area | Cases |
| :--- | :--- |
| Receipt seal / run_command | C01–C04 |
| Response envelope / budget / provenance | C05–C06, C23, C24 |
| Context graph / archive / compile / export / merge | C07–C11 |
| Ledger hash/journal/verify/tamper/digest/local-first | C12–C16 |
| Read/write/patch/edit/search/exec/status | C17–C24 |
| Audit PASS/FAIL/INCONCLUSIVE/claims/diff/repo | C25–C28 |
| Plugin listing/manifests/bridge (gitops/repomap/ci) | C29–C34 |
| End-to-end mixed vertical slice | C35 |
