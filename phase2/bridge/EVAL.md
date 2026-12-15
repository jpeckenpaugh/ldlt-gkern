# Phase 2 Bridge Evaluation: Embedded CPython vs Python Sidecar

**Decision for Phase 2 implementation:** ship the persistent Python sidecar
defined in `phase2/BRIDGE_PROTOCOL.md` (`phase2/bridge/plugin_host.py`).
Embedded CPython (via `libpython3.15` FFI) is evaluated here as the
alternative; it is not required for G2. This document defines the criteria,
measurement protocol, and expected evidence so a later phase can revisit the
decision without re-litigating definitions.

Host note: `grounded-kernel/.venv` is Python 3.15; a shared `libpython3.15`
library exists on the host (`grounded-kernel/.venv/bin/python` linked against
system/Homebrew/venv Python installation; locate with `otool -L` on macOS /
`ldd` on Linux or `python3.15-config --ldflags --embed`). A thin probe can
load it via `#[link(name = "python3.15")]` or `dlopen` and call
`Py_InitializeEx`, but no PyO3 crate is cached offline, so embedded would mean
hand-written CPython C-API FFI (refcounts, GIL, exception translation,
`PyObject` <-> `serde_json::Value` marshalling, subinterpreter caveats).

---

## 1. Evaluation criteria

Score each option on the following dimensions, using the same benchmark
script/fixtures and host:

### 1.1 Startup cost

- **Cold start to first plugin call:** spawn Rust core + initialize bridge +
  import real `grounded_kernel.plugins` + load `gitops` + answer
  `manifest`/first `invoke`. Measure wall time from Rust process start to first
  plugin response (not just interpreter startup), 10 runs: median, min, max,
  stddev.
- **Warm per-invoke overhead:** 50 sequential `gitops.git_log` invokes in one
  kernel session; measure total and per-call wall time (Rust core receipt time
  vs bridge framing/JSON parse overhead), payload bytes each way, number of
  round trips (sidecar: 1 invoke + 1 host.exec + 1 response; embedded: 0 IPC +
  in-process callback).
- **Listing/manifest-only path:** `status`/`list_plugins` must not pay
  interpreter/plugin costs in either design (Rust embeds the at-rest registry;
  sidecar lazy). Verify sidecar is not spawned.
- **Session lifecycle:** cost of shutdown/teardown; sidecar process spawn
  overhead vs embedded initialization per kernel session.

### 1.2 Packaging and deployment

- **Sidecar:** requires the venv interpreter path (`--oracle-python`) and
  `grounded-kernel/src` (PYTHONPATH); packaging/relocation must ship or locate
  them; process startup env and pipe setup; stdlib-only helpers; one extra
  OS process per session; works with system python changes independently of
  Rust binary; no dynamic libpython linkage in core binary.
- **Embedded:** requires linking/loading `libpython3.15` (shared lib name and
  rpath differ macOS/Linux; Homebrew/venv paths non-portable), Python stdlib
  discovery (`PYTHONHOME`/prefix), venv site-packages resolution, GIL
  initialization/finalization, signal handling conflict with Rust process
  group/timeout logic (`SIGALRM` risks), crash/segfault or C extension fault
  takes down Rust core, memory leaks/refcount bugs, build complexity and
  licensing of linking CPython (PSF license compatible but distribution
  obligations differ). Package size and link-time audit impact documented.

### 1.3 Isolation and failure behavior

- **Sidecar:** process boundary isolates plugin exceptions, `sys.exit`,
  crashes/segfaults (CPython extension bugs), memory growth, and module
  global state per session; can be killed by process group on timeout; failure
  observed as EOF/timeout -> honest quarantine `plugin host protocol error`;
  can be restarted by future supervisor; environment/cwd confined per process;
  however plugin Python code still runs with user privileges and direct
  filesystem access (same as embedded; not a sandbox — see D-10).
- **Embedded:** no process isolation; plugin `sys.exit`/fatal faults kill or
  corrupt core; GIL serializes plugin calls with any other Python-capable
  threads (core is single-threaded per session, but timeout/cancellation while
  Python code blocks is hard: cannot safely interrupt arbitrary Python code
  without signals or subinterpreters); resource limits/timeout rely on signals
  (macOS/Linux signal-safety issues with Rust); exception handling must clear
  Python error state and prevent tracebacks leaking into payloads.
- **Crash/restart test:** kill sidecar mid-invoke (SIGKILL), send malformed
  NDJSON/frame >16 MiB, assert quarantine + no leaked process; for embedded
  probe, inject plugin exception/KeyboardInterrupt (if probing) and document
  whether core remains usable.

### 1.4 API compatibility and correctness

- **Sidecar:** real `grounded_kernel` package imported unmodified;
  `PluginContext`/`PluginHandle` contract reproduced in host shim; exact
  Python types for `CommandReceipt`, exceptions (`KernelError`), module
  `VERBS`/`manifest()` validation; callbacks always via `host.exec`; outputs
  captured as payload/receipts and rebuilt by Rust `make_response` exactly
  once; float/int/string JSON parity through wire (serde_json preserves
  ints/floats; key order in payload is carried in sidecar JSON line and parsed
  by preserved-order map). Wire JSON must use `ensure_ascii=True`,
  separators compact to stay single line; non-ASCII payload survives as
  escapes and re-serializes identically in core. Test Unicode/emoji/control
  payload round-trip.
- **Embedded:** direct C-API calls avoid wire encoding (no JSON reparse),
  but must marshal Python dict/list/str/int/float/None to an ordered Rust
  value preserving insertion order (build `IndexMap`/serde_json `Map` from
  `PyDict_Next` order), handle Python bool-as-int subclass, ints beyond i64,
  Unicode surrogate issues, exceptions -> failure strings with exact
  `TypeName: msg` formatting, and provide callback objects implementing
  `ctx.run`/`ctx.respond` from Rust to Python (creating Python classes/functions
  via C API or importing a small Python shim — the latter still requires
  `plugin_host.py`-like shim, just in-process). Importing real modules mutates
  process sys.modules; unloading/reloading for quarantine requires
  `importlib` module removal semantics matching PluginHandle.
- **Parity:** both options must produce identical normalized results for
  C29–C34 and keep plugin output flowing through Rust core budget/provenance
  and broker receipts/policy. Sidecar has one JSON round trip per callback;
  embedded removes wire overhead but adds ABI/marshalling complexity.

### 1.5 Token economy / discovery size

Measure regardless of transport (transport-independent, pin in metrics):

- `verb_list_plugins` payload token_estimate = `len(default_json(payload)) // 4`
  for full 13-plugin listing; must match Python oracle exactly (parity C29).
- Per-plugin manifest+VERBS token estimate for `gitops`, `repomap`, `ci` and
  sum for all 13; estimate for selected-three subset (if future discovery
  filters verbs). Report listing does not include VERBS (only one-line
  purpose per plugin); manifests are fetched on demand from sidecar and not
  injected into model context automatically. State bytes vs estimated tokens.
- Compare bridge overhead in bytes per invoke (request/response/JSON escaping
  of receipts) for a typical `git_log` and `ci` response; this is transport
  cost, not model tokens, but relevant to CPU/startup trade-off.

---

## 2. Measurement protocol and expected artifacts

Create `phase2/measurements/bridge_eval.json` (+ human summary in
`phase2/measurements/COMPLEXITY.md` or `bridge/EVAL_RESULTS.md`):

```json
{
  "host": {"os": "...", "arch": "...", "rustc": "...", "python": "3.15.0",
           "venv_python": "<path>", "libpython": "<path or null>", "sqlite": "3.54.0"},
  "sidecar": {
    "cold_start_ms": {"runs": [..], "median": 0, "min": 0, "max": 0},
    "warm_invoke_git_log_ms": {"runs": [..], "median": 0, "per_call_avg": 0},
    "payload_bytes": {"manifest_gitops": 0, "invoke_git_log_req": 0, "resp": 0,
                      "host_exec_req": 0, "host_exec_resp": 0},
    "rss_mb": {"rust_core": 0, "sidecar": 0},
    "listing_token_estimate": 0,
    "manifest_token_estimates": {"gitops": 0, "repomap": 0, "ci": 0, "all13": 0},
    "failure_injection": {"kill_mid_invoke": "quarantined", "malformed_json": "...",
                           "frame_over_limit": "..."}
  },
  "embedded_probe": {
    "attempted": true,
    "libpython_path": "...",
    "init_ms": 0,
    "import_gitops_ms": 0,
    "invoke_ms": 0,
    "notes": "what worked/failed; FFI sketch; crash/refcount/GIL issues observed",
    "packaging_blockers": [],
    "isolation_risks": []
  },
  "decision": {
    "chosen": "sidecar",
    "rationale": [...],
    "revisit_if": ["e.g. >Xms per-invoke IPC overhead at p95", "packaging requires single binary", "sidecar failure rate unacceptable"]
  }
}
```

Measurement rules:

- Run on the same host, same temp filesystem, no debugger/profiler attached,
  after one warm-up build; pin debug build for parity-like comparison and also
  record release build numbers (Rust core release built offline); state build
  profile.
- 10 runs cold, 50 invocations warm; report all runs or summary stats;
  remove outliers only if documented. Use monotonic clock; payload bytes
  measured from actual JSON lines; RSS from `/usr/bin/time -l` (macOS
  `maximum resident set size` bytes) or `/usr/bin/time -v` (Linux
  `Maximum resident set size (kbytes)`) and sidecar process sampled via
  `ps -o rss=` before/after peak invocation if needed (state method).
- Embedded probe is exploratory: verify `libpython3.15` locatable, attempt
  minimal `Py_InitializeEx` + import `grounded_kernel.plugins.gitops` + call
  `manifest()` via raw FFI or ctypes; record init/import timings and whether
  process survives finalize; do not replace the sidecar in Phase 2. If raw
  FFI probe is too costly, record "not attempted / reason" honestly rather
  than fabricating numbers.
- Decision matrix in prose: for Phase 2, sidecar wins on API compatibility
  (real unmodified package, exact exception types), isolation/failure
  containment, offline build simplicity (no libpython linkage/PyO3), and
  bounded scope; loses on one process + IPC/JSON overhead (measured) and
  requires venv path packaging. Embedded wins on single-process/warm latency
  in principle; loses on C-API/marshalling risk, GIL/crash isolation,
  libpython/venv packaging portability, and no cached PyO3 offline. Revisit
  only if measurements show sidecar overhead dominates realistic sessions or
  packaging requires a single binary; then design a proper embedding with
  crash/refcount tests, not an ad-hoc `libpython` link in critical path.

Expected rough expectations (record actuals; do not force these numbers):
sidecar cold start tens of ms to low hundreds on Python 3.15; warm invoke
sub-millisecond to a few ms excluding command execution; embedded init
comparable to interpreter init without process spawn; token listing unchanged
because Rust core computes responses itself. Any surprising result (e.g.
sidecar cold start >1 s on warm filesystem) should be investigated and
recorded with cause before declaring G2.
