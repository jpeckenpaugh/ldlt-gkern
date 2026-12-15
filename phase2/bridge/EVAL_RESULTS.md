# Phase 2 Bridge Evaluation Results: Embedded CPython vs Python Sidecar

**Decision: ship the persistent Python sidecar** (`phase2/bridge/plugin_host.py`),
matching `phase2/BRIDGE_PROTOCOL.md` and `phase2/bridge/EVAL.md`. Embedded
CPython was probed with a real raw C-API `dlopen` probe (not a stub); it is
viable for warm in-process calls but is not chosen for Phase 2.

Machine-readable measurements: `phase2/bridge/eval_measurements.json`.
Probe scripts: `phase2/bridge/probe_bridge_eval.py` (sidecar/direct
measurements) and `phase2/bridge/probe_embed.c` (embedded CPython probe).
Tests: `phase2/bridge/tests/` (25 stdlib unittests; see
`python3 -m unittest discover -s phase2/bridge/tests -p 'test_*.py' -v`).

## Host and build profile

| Field | Value |
| :--- | :--- |
| OS / arch / CPU | macOS-27.0.1-arm64-arm-64bit / arm64 / Apple M4 |
| rustc / cargo | rustc 1.99.1 (58cf8f9c3 2026-10-13) / cargo 1.99.1 (5f94df478 2026-08-27) |
| Python | 3.15.0 |
| Venv interpreter | `/Users/jarad/git/ldlt-gkern/grounded-kernel/.venv/bin/python` |
| libpython | `/Users/jarad/.local/share/uv/python/cpython-3.15.0-macos-aarch64-none/lib/libpython3.15.dylib` |
| SQLite | 3.53.1 |
| Git | git version 2.54.0 (Apple Git-157) |

No Rust core process is involved in these bridge numbers (the Rust core crate
is owned by another implementer and was not built/benchmarked by this
subagent). The role of the Rust core/host loop is played by the real test
host driver `phase2/bridge/tests/bridge_testlib.py`, which spawns the real
`plugin_host.py` subprocess, executes `host.exec` commands itself with real
`git`/`bash` in an isolated temp workspace/HOME, applies the default bridge
policy, and builds sealed receipts. No production plugin logic is mocked.

Reproduce:

```bash
cd /Users/jarad/git/ldlt-gkern
python3 phase2/bridge/probe_bridge_eval.py \
  --json-out phase2/bridge/eval_measurements.json
```

## Sidecar measurements (actual)

All wall-clock numbers use `time.perf_counter()` in the host driver around
real subprocess/protocol operations; all runs are retained in
`eval_measurements.json` (no outliers removed).

### Cold start to first plugin response (10 fresh sidecars)

Wall time from before `Popen(plugin_host.py)` through `manifest(gitops)`
returning `status: loaded` (includes interpreter spawn, package/plugin import,
manifest contract validation, and one NDJSON request/response):

| runs | median | min | max | mean | stdev |
| :--- | ---: | ---: | ---: | ---: | ---: |
| [47.798, 47.673, 47.977, 48.237, 48.326, 48.228, 47.611, 48.553, 51.865, 47.612] | **48.103 ms** | 47.611 ms | 51.865 ms | 48.388 ms | 1.265 ms |

Direct baseline (10 fresh oracle venv processes running
`python -c "import grounded_kernel.plugins.gitops as m; m.manifest()"`,
no protocol): median **53.09 ms** (min 52.278, max 56.056, mean 53.918,
stdev 1.636). Bare interpreter startup (`python -c pass`, 10 runs): median
**11.899 ms** (min 11.491, max 12.34). The sidecar's cold path is comparable to
a direct one-shot plugin invocation on this host; the protocol/JSON layer is
not a material cold-start penalty. `status`/`list_plugins` do not spawn the
sidecar in the Rust core by design (at-rest registry), so listing costs no
Python startup.

### Warm per-invoke overhead (50 sequential `gitops.git_log` invokes, one session)

Temp 2-commit git repo, `git_log(path=".", limit=3)`, budget 400. Each invoke
is: invoke request -> host.exec callback to host driver -> real `git` process +
sealed receipt -> host.exec response -> sidecar wraps real `CommandReceipt` and
returns descriptor -> final response. 50 total wall: **497.702 ms**.

| metric | value |
| :--- | ---: |
| per-call median | **9.618 ms** |
| per-call min / max | 8.536 / 14.577 ms |
| per-call p95 | 11.915 ms |
| per-call average | 9.954 ms |
| receipt `duration_ms` average (real `git` process time) | 8.74 ms |
| per-call average excluding receipt command duration | **1.214 ms** |

So bridge framing + JSON + sidecar/host round trip adds about **1.2 ms per
invoke** on top of the brokered command duration (the test host driver's own
Python work is included in that residual). Round trips per `git_log` invoke:
3 sidecar<->host wire messages (`invoke` request, `host.exec` request,
`host.exec` response) + 1 final `invoke` response (plus the host executes the
real command). Payload bytes measured from actual wire lines (ASCII compact
JSON, no trailing newline counted):

| frame | bytes |
| :--- | ---: |
| `manifest(gitops)` request / response | 401 / 559 |
| `invoke(gitops.git_log)` request / response (typical) | 487 / 707 |
| `host.exec` request / response (typical `git log`) | 287 / 461 |
| `invoke(ci.ci)` request / response (typical pass fixture) | 505 / 938 |

### Listing and manifest discovery token economy

Token estimate uses `len(json.dumps(payload, default=str)) // 4` (Python default
separators, `ensure_ascii=True`).

- `verb_list_plugins` payload shape `{"plugins": <listing>, "count": 13}`:
  **345 tokens**, 1,382 `default_json` bytes. Listing is at-rest (one purpose
  line per plugin; no VERBS; Rust core serves it without sidecar spawn).
- Per-plugin manifest+VERBS discovery payload shape
  `{"plugin": <name>, "manifest": <module manifest()>, "verbs": <module VERBS>}`:
  - `gitops`: **123 tokens**
  - `repomap`: **113 tokens**
  - `ci`: **57 tokens**
  - selected three sum: **293 tokens**
  - all 13 modules loaded via real sidecar manifest calls: **1,403 tokens**
    (`atheneum` 125, `ci` 57, `context_manage` 129, `envoy` 125, `gitops` 123,
    `llmgrep` 64, `magellan` 139, `memoria` 179, `mirage` 120, `repomap` 113,
    `scaffold` 71, `splice` 63, `web` 95). All 13 returned `status: loaded`.
  Manifests are fetched on demand through the bridge and are not injected into
  model context alongside the listing.

### Memory

- Sidecar RSS: `ps -o rss= -p <sidecar pid>` sampled after each of 50 warm
  invokes; resident **32.67 MB** (median = max sampled; all 50 samples
  32.67 MB rounded to 0.01 MB). This includes real `grounded_kernel` package
  import + real plugins in the sidecar process.
- Rust core RSS: not measured here (`rust_core: null` in JSON); core-rs is
  implemented by another subagent. Early Phase 2 measurement harness should
  fill this in for a mixed scenario.

### Failure injection behavior

- Malformed incoming JSON line: sidecar replies JSON-RPC `-32700` Parse error
  (`id: null`) and remains alive; subsequent `list_plugins` succeeded.
- Frame over 16 MiB: sidecar exits nonzero (rc=1) with stderr
  `plugin_host: frame exceeds 16 MiB` (Rust host kills/quarantines on framing
  errors; sidecar also fails fast).
- Kill sidecar mid-invoke: host observed `host.exec` callback in flight, sent
  SIGKILL to the process group (rc=-9), stdout reached EOF promptly, no live
  child held pipes. Rust's authoritative quarantine reason mapping is
  `plugin host protocol error: ...` (covered by Rust bridge tests per spec).
- Nested unexpected message while awaiting `host.exec`: sidecar exits nonzero
  with protocol diagnostic (unit test).
- Broker policy denial (`cwd outside workspace`, non-allowlisted executable,
  invalid cwd): sidecar raises real `grounded_kernel.errors.KernelError` in the
  plugin; plugin invocation quarantines with exact
  `"<plugin>.<verb> raised KernelError: host.exec denied: ..."` reason; later
  invokes return `-32003` quarantine error from sidecar cache (Rust is
  authoritative for public refusal). Unit tests verify.

## Embedded CPython probe (actual)

`phase2/bridge/probe_embed.c` was compiled with `/usr/bin/clang -O2 -ldl` and
run 10 times against the real `libpython3.15.dylib`, with `PYTHONHOME` set to
the uv base prefix, `grounded-kernel/src` inserted into `sys.path`, and the real
`grounded_kernel.plugins.gitops` imported via `PyImport_ImportModule`.
The probe uses `dlopen` + `dlsym` raw C API (`Py_InitializeEx(0)`,
`PyObject_CallObject(manifest_fn, NULL)`, `Py_FinalizeEx`) — no PyO3, no
link-time libpython dependency, no Python shim for ctx.run/respond.

| metric (median of 10) | value |
| :--- | ---: |
| `Py_InitializeEx` (init_ms) | **4.363 ms** (runs 4.064–4.853) |
| sys.path setup | 0.073 ms (0.069–0.090) |
| import real `gitops` (includes package init) | **34.767 ms** (33.480–36.109) |
| `manifest()` call (invoke_ms) | **0.000–0.001 ms** (per-call C API call) |
| `Py_FinalizeEx` | 6.274 ms (5.959–7.196) |
| total inside probe process | **51.995 ms** (50.333–54.153) |
| peak RSS (`getrusage` maxrss) | **35.31 MB** |

Manifest returned
`{'name': 'gitops', 'purpose': 'gitops receipted repository inspection and guarded mutations'}`.
Finalize returned `0`; the process survived finalize and exited normally.

Exception-state probe: `PyRun_SimpleString("raise RuntimeError('probe-boom')")`
returned `-1`; `PyErr_Occurred()` / `PyErr_Clear()` followed by another
`manifest()` call succeeded (`usable_after_clear=1`). This confirms simple
exception clearing works with raw FFI, but it also shows why embedded needs
explicit error-state management. `KeyboardInterrupt`/`SystemExit`/segfault
were **not** injected in-process: they cannot be safely contained in the core
process, which is one of the isolation reasons not to embed in Phase 2.
The probe only called `manifest()` (no `ctx.run`/`ctx.respond` shim); an
embedded implementation would still need to build Python-visible callback
objects implementing `ctx.run`/`ctx.respond` and marshal ordered payloads,
receipts, exceptions, and receipts-issued validation.

## Decision and rationale

Chosen: **persistent Python sidecar** (`plugin_host.py`).

Sidecar wins for Phase 2 on:
- **API correctness with real unmodified plugins**: imports real
  `grounded_kernel` and exact `CommandReceipt`/`KernelError` types, mirrors
  `PluginHandle._load`/validation/exception mapping, and captures
  `ctx.respond` for Rust `make_response`. No C-API marshalling or reimplemented
  plugin logic.
- **Isolation and failure behavior**: process boundary isolates plugin
  exceptions, `sys.exit`, crashes/segfaults, and module state; Rust can kill
  the process group on timeout/shutdown/crash and quarantine honestly.
- **Offline build/packaging simplicity**: no libpython link/rpath, no PyO3
  crate (none cached offline), no ABI/refcount/GIL audit in the Rust core;
  only the venv interpreter path + `grounded-kernel/src` and stdlib helpers.
- **Measured overhead is small**: cold first manifest ~48 ms, warm per-invoke
  residual ~1.2 ms over real command duration, RSS ~33 MB; listing is served
  from the Rust at-rest registry without spawning the sidecar.

Embedded wins in principle on warm call latency and process count
(in-process `manifest()` microseconds, init ~4 ms, roughly the same total
~52 ms on this host because package import dominates, ~35 MB RSS) but loses
on raw FFI/marshalling risk, GIL/signal/timeout conflict, crash/SystemExit
containment, libpython/venv portability, and the fact that a `ctx.run`/`ctx.respond`
shim still has to exist in Python or be built via C API. Revisit only if
sidecar per-invoke overhead dominates realistic sessions (e.g. p95 residual
grows beyond a few ms), packaging requires a single binary, or sidecar
lifecycle cost is unacceptable; any revisit needs a proper embedding design
with crash/refcount/exception regression tests, not an ad-hoc libpython link.

## Risks and caveats

- **Packaging/relocation**: sidecar depends on locating the oracle venv Python
  (or `--oracle-python`) and `grounded-kernel/src` via `PYTHONPATH`; missing
  paths become import/quarantine failures, not silent fallback.
- **Plugin side effects remain trusted in-repo code**: real plugins still have
  user-privilege direct filesystem access (`repomap` scans, `ci` writes its log
  under isolated `$HOME`); this is not a sandbox (D-10). Sidecar confines the
  process cwd/env, and all commands go through `host.exec`, but direct
  filesystem reads/writes by plugin Python code are bounded only by the
  isolated temp HOME/workspace.
- **Wire JSON**: all frames use `ensure_ascii=True` compact JSON; non-ASCII
  payloads round-trip as escapes (tested with emoji/é in `git_diff`). Float
  formatting limits remain per PARITY_CONTRACT G-09; in-scope plugins work on
  the wire because Python emits the actual JSON float text and Rust preserves
  it.
- **Spec discrepancy observed**: `PARITY_CONTRACT.md` §7 mentions
  `BridgeHostError(message)` for broker denials, while normative
  `BRIDGE_PROTOCOL.md` §2/§3.3/§4/§4.2/§6 (and §7 plugin ops) require real
  `grounded_kernel.errors.KernelError(message)` and quarantine reason
  `... raised KernelError: ...`. `plugin_host.py` follows the detailed bridge
  protocol (`KernelError`); flagged for lead/spec reconciliation.
- **Rust core integration**: numbers here cover sidecar/host-protocol behavior
  only; Rust core RSS, spawn laziness, and authoritative quarantine Response
  mapping are validated by the Rust bridge test suite owned by the core
  implementer.
- **Timing variance**: runs are on one M4 host with filesystem cache warm;
  full run lists are in `eval_measurements.json`; the final cold run set
  includes one ~51.9 ms outlier and an earlier probe run had a ~77 ms
  first-run outlier; medians/stdevs reported without dropping runs.
