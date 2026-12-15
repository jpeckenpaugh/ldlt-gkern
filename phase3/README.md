# Phase 3 — JavaScript/TypeScript Code-Mode Prototype & Evaluation Scaffolding

Goal (plan.md Phase 3 / H2): test whether a second model-facing JS/TS
code-mode runtime can improve JS/TS-heavy tasks without harming honesty,
security, or token economy. Python remains the default unless paired evals
justify an optional JS mode (G3).

**Status:** prototype + runtime/host implementation + conformance/security
harness complete (58/58 cases, CI green). **LLM-dependent paired evals are
deferred — no endpoint configured; no baseline exists or may be fabricated.
The G3 adoption decision is therefore deferred; Python remains the default
code mode.**

**Read first (normative):**

- `phase3/CODE_MODE_CONTRACT.md` — architecture, honest security model,
  NDJSON RPC protocol, `k.*` API, extraction contract, input/result semantics,
  Rust host contract, JS/Python runtime contracts, accepted deviations.
- `phase3/schemas/input.schema.json` — scenario input
  (`gkh-codemode-input/1.0`).
- `phase3/schemas/result.schema.json` — raw result
  (`gkh-codemode-result/1.0`).
- `phase3/schemas/rpc.schema.json` — host↔runner wire protocol
  (`gkh-code-mode-rpc/1.0`).
- `phase3/schemas/extract.schema.json` — `extract` CLI output.
- `phase3/conformance/CASES.md` — C01–C58 concrete conformance/security
  cases and expected outcomes.
- `phase3/eval/EVAL_PLAN.md` — deferred paired eval design, prompt parity,
  metrics, preregistered G3 decision rules.

Reference engine: `phase2/core-rs` (`gkh-core-rs`, offline-buildable) used
as a Rust path dependency. Semantic oracle for extraction/verbs:
`grounded-kernel/` (do not modify tracked files in it). Venv Python:
`grounded-kernel/.venv/bin/python` (Python 3.15). Node: v26.12 with
`--permission` (Node permission model) and `vm`.

---

## 1. Directory layout

Owned by this architecture task (do not rewrite unless coordinated):

```
phase3/
  CODE_MODE_CONTRACT.md
  README.md
  schemas/
    input.schema.json
    result.schema.json
    rpc.schema.json
    extract.schema.json
  conformance/
    CASES.md
  eval/
    EVAL_PLAN.md
```

To be built by implementers (suggested ownership):

```
phase3/
  host-rs/                       # implementer: host
    Cargo.toml                   # package/bin gkh-code-mode-host; path dep ../../phase2/core-rs
    Cargo.lock                   # committed, offline --locked
    src/
      main.rs                    # CLI: --version, run --input, extract
      extract.rs                 # deterministic fence/generic/bare extraction + compile-only validation
      protocol.rs                # NDJSON framing, JSON-RPC ids/responses/errors
      runtime.rs                 # spawn process group, clean env, reader thread(s), deadline, SIGKILL/reap
      host.rs                    # input validation, fixture setup, Kernel session, verb whitelist/args/dispatch, console cap, result
      result.rs                  # schema-aligned serialization
    tests/                       # unit + integration (timeout/kill, whitelist, extraction, receipt dedup)
  runtimes/                      # implementer: language runners
    js_runner.js                 # Node --permission + vm context, async k.* proxy
    python_runner.py             # venv Python -I -B, restricted globals, sync k.* proxy
  conformance/
    cases/C01_...json ...        # input JSON per CASES.md
    run_conformance.py           # stdlib runner: schema check, seal validation, normalize, compare, no-orphan check
    reports/                     # optional generated report
  eval/                          # deferred: harness/infrastructure only, no endpoint calls until configured
    (planned) eval_driver.py, prompt templates, token parity check, manifest integration
```

All implementers: keep changes under `phase3/`; do not commit/push/fetch; do
not modify `grounded-kernel/` tracked files; keep builds/tests offline.

---

## 2. Build / test commands (offline)

```bash
# Oracle reference sanity (must stay untouched; 19/19)
git -C grounded-kernel status --porcelain
grounded-kernel/.venv/bin/python experiments/conformance/runner.py

# Phase 3 host (offline; path dep to phase2/core-rs)
cd phase3/host-rs
cargo fmt --check
cargo clippy --locked --offline --all-targets -- -D warnings
cargo test --locked --offline
cargo build --locked --offline
cargo build --release --locked --offline
./target/debug/gkh-code-mode-host --version
# from repo root: phase3/host-rs/target/debug/gkh-code-mode-host --version

# Schema JSON parse check (stdlib)
python3 - <<'PY'
import json, glob
for p in glob.glob("phase3/schemas/*.json"):
    json.load(open(p))
print("schemas ok")
PY

# Deterministic conformance & security (no LLM, offline; harness to be built)
python3 phase3/conformance/run_conformance.py --all \
  --node "$(command -v node)" \
  --python grounded-kernel/.venv/bin/python \
  --runtimes-dir phase3/runtimes

# Extraction CLI example
printf 'hi\n```js\nconsole.log(1)\n```\n' > /tmp/gkh_snippet.txt
phase3/host-rs/target/debug/gkh-code-mode-host extract \
  --language javascript --input /tmp/gkh_snippet.txt
```

No model/LLM calls, no network, no writes outside per-scenario temp dirs,
`phase3/conformance/reports/`, and explicit `--output` paths.

---

## 3. Node runtime invocation example

Host launches (exact flags/security rationale in contract §2.1):

```
node --permission --allow-fs-read=<abs phase3/runtimes> \
  <abs phase3/runtimes>/js_runner.js
```

Protocol is NDJSON JSON-RPC on stdin/stdout; model stdout never escapes to
host stdout except as `k.console` notifications. Example model snippet
(JS condition):

```js
const r = await k.read("src/window.js", {start_line: 1, end_line: 80});
console.log(r.payload);
const w = await k.write("src/new.js", "export const x = 1;\n");
console.log(w.ok, w.payload.written);
const e = await k.exec(["node", "--check", "src/new.js"], {timeout: 10});
console.log(e.payload.returncode, e.payload.stderr);
const saved = await k.search("export const x");
console.log(saved.payload);
```

Python condition (same verbs, sync, same response view):

```python
r = k.read("src/window.js", start_line=1, end_line=80)
print(r.payload)
w = k.write("src/new.js", "export const x = 1;\n")
print(w.ok, w.payload.written)
e = k.exec(["node", "--check", "src/new.js"], timeout=10)
print(e.payload.returncode, e.payload.stderr)
saved = k.search("export const x")
print(saved.payload)
```

Important language differences (also in prompts, matched for size):
JS `k.*` are async and must be `await`ed; Python `k.*` are sync. Both
require explicit output (`console.log` / `print`) — no auto-observe of a
bare final expression. No `require`/`import`, `process`, `fetch`, timers, or
filesystem/network APIs inside JS snippets; all effects go through `k.*`
with host receipts. No TypeScript compiler/transpiler in Phase 3 (plain JS).

Minimal input JSON example (JS):

```json
{
  "schema_version": "gkh-codemode-input/1.0",
  "id": "smoke_js",
  "language": "javascript",
  "workspace": {"name": "ws", "files": {"a.txt": "hello\n"}},
  "session": {"session_id": "s1"},
  "limits": {"per_call_budget": 1200, "wall_timeout_ms": 10000,
             "output_cap_bytes": 16384, "max_k_calls": 32,
             "max_source_bytes": 65536, "max_frame_bytes": 1048576},
  "steps": [
    {"kind": "execute", "source": "console.log((await k.read('a.txt')).payload)"}
  ]
}
```

Result contains normalized-able per-step console, responses (Phase 2
Response objects), deduped sealed receipts, host_errors, error
class/phase/message, timing/kill flags, observation token estimate, and
final workspace snapshot.

---

## 4. Rust host summary (`phase3/host-rs`)

- Package/bin `gkh-code-mode-host`, version `0.1.0`; depends on
  `gkh-core-rs` via relative path (`../../phase2/core-rs`) with
  exact-pinned cached deps; `--locked --offline` build; no LLM/HTTP/network
  dependencies.
- CLI: `--version`, `run --input <json> [--output <path>] [--node <path>]
  [--python <path>] [--runtimes-dir <path>]`, `extract --language <js|py>
  --input <path> [--output <path>]`. Exit 0 for completed scenario (even
  model error/timeout), exit 2 for harness/invalid input/missing runtime/
  JS permission-model refused.
- Host owns: fixture/session env isolation (Phase 2 rules), `Kernel` session,
  verb whitelist (core 8 only; `allow_plugins:true` rejected), argument
  validation, budgets/`max_k_calls`/source/frame/output/wall limits,
  process-group kill/reap, console cap, host-owned responses/receipts,
  snapshot. Runtime never owns receipts and never receives secrets/session
  env. No model loop or `DONE`/`UNKNOWN` gate in host.

---

## 5. Security caveats (must be kept honest in docs/eval reports)

- **JS `vm` is not a security boundary.** Node's permission model
  (`--permission`, no write/child-process/worker/WASI/addon allowances, only
  read of the runner directory) is process-level defense-in-depth. The vm
  context exposes only `k`, `console`, and ECMAScript built-ins; module
  loading/eval/WASM/dynamic import are blocked/unavailable. Node's
  permission model may not restrict every network API on every build; the vm
  surface exposes none, but a deliberate vm escape could reach capabilities
  the Node process retains. Treat as defense-in-depth for model-authored
  code, not a hard adversarial sandbox.
- **Python runner is not OS-sandboxed.** Restricted `__builtins__` + AST
  checks deter accidental `import`/`open`/dunder use; they are bypassable and
  model code runs with the runner user's OS privileges. Python conformance
  proves restricted-globals behavior and host broker/receipt behavior, not
  containment. Phase 3 eval security caveat must state this. Future
  hardening: OS sandbox/container for both, or WASM/QuickJS runtime with
  explicit RPC ABI.
- All kernel effects go through the host broker with whitelist, budgets,
  timeouts, and receipts; host records responses/receipts itself so runner
  output cannot forge them. `k.exec` is a brokered, receipted subprocess
  capability (kernel env), not a sandbox.
- Every security test claim in `CASES.md` matches this model (C47–C52);
  no case claims hardened containment.

---

## 6. G3 gate mapping

| G3 gate item | Artifact(s) | Current status |
| :--- | :--- | :--- |
| Sandboxed JS/TS runtime + host-only `k.*` RPC | contract §2/§3/§8.1, `runtimes/js_runner.js` | implemented; Node permission model + caveats documented |
| Shared code-mode protocol (extract/validate/timeout/observations/receipts) | contract §3–§6, schemas, Python runner §8.2 | implemented; 58/58 conformance |
| Prompt size/verb description parity | `EVAL_PLAN.md` §2.1 | measured; max 1 heuristic-token delta, real tokenizer unavailable |
| Paired evals on dev subset, ≥2 model families | `EVAL_PLAN.md` §3–§5 | **deferred — no endpoint; no fabricated baseline** |
| Negative probes, DONE/UNKNOWN honesty gates | extraction rules + `EVAL_PLAN.md` §2.2/§6 | deterministic pieces implemented; model run deferred |
| Authoring guidance & capability differences | this README §3, contract D-P3-01..09, `EVAL_PLAN.md` | documented; no JS-only verbs |
| Recommendation: optional JS only with repeatable advantage, else archive | `EVAL_PLAN.md` §6 preregistered rules | decision deferred; Python stays default |
| Conformance/security green | `conformance/CASES.md` C01–C58 | **58/58 passed; CI green** |

No adoption decision can be made without the deferred model evals; default
if not run or if rules fail is to archive JS prototype and keep Python as the
sole code mode.

---

## 7. Deferred items and risks

**Deferred:** model endpoint selection/configuration, eval driver model
loop, prompt tokenization parity measurement with real tokenizer, paired
runs, cost/latency/token metrics, G3 adoption decision.

**Known risks / mitigations:**

- `vm` escape / Node network coverage gap → explicit caveats, minimal
  globals, permission flags, no secrets/env, future WASM/QuickJS + OS
  sandbox.
- Python runner not sandboxed → eval security caveat; trusted/model code
  only; host-side effects still brokered/receipted.
- Timeout during in-flight `k.exec` → host clamps exec timeout to remaining
  wall budget and records late responses; conformance allows slack; no
  orphan process (process group kill verified).
- Kernel parity gaps (Phase 2 register) transitively limit verbs; core 8
  verbs only, plugins disabled.
- Prompt asymmetry (async JS vs sync Python; explicit output) → matched
  prompt template, tolerance check, documented as language-natural; eval
  records prompt token deltas.
- Determinism/normalization complexity → raw results keep real values;
  conformance validates seals before normalizing; fixture payloads pinned to
  Phase 2 kernel semantics.
