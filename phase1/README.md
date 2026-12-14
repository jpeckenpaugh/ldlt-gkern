# Phase 1 — Polyglot Adapter Protocol Spike

One capability (`git_status`) implemented three ways behind one host-owned
protocol (`gkh-adapter/1.0`):

| adapter id | transport | implementation |
| :--- | :--- | :--- |
| `python-gitops` | sidecar (JSON-RPC 2.0 stdio) | reuses `grounded-kernel` `plugins/gitops.py:git_status` |
| `node-gitops` | sidecar (JSON-RPC 2.0 stdio) | Node v26 sidecar, host/exec callback only |
| `rust-gitops` | WASM core ABI (wasmtime 27) | Rust guest, `wasm32-unknown-unknown`, imports only `gkh.*` |

The host (`gkh-adapter-host`) owns policy, execution brokering, command
receipts/seals, budgets/truncation, timeouts and provenance. Adapters only
implement the verb and request commands through the host.

**Read first:**

- `phase1/PROTOCOL.md` — normative protocol, ABI, CLI, budget, receipt seal,
  error codes, security model.
- `phase1/schemas/*.schema.json` — descriptor, policy, manifest, discovery,
  receipt, response schemas.
- `phase1/wit/adapter.wit` — normative capability interface (component-model
  target; Phase 1 core-WASM JSON ABI is equivalent).
- `phase1/conformance/CASES.md` — conformance/security cases and
  normalization rules.

---

## Proposed directory layout

Owned by the protocol architect (this change, do not edit in implementer work):

```
phase1/
  PROTOCOL.md
  README.md
  wit/adapter.wit
  schemas/adapter-descriptor.schema.json
  schemas/policy.schema.json
  schemas/manifest.schema.json
  schemas/discovery.schema.json
  schemas/receipt.schema.json
  schemas/response.schema.json
  conformance/CASES.md
```

To be built by implementers:

```
phase1/
  host-rs/
    Cargo.toml                 # package + binary "gkh-adapter-host", wasmtime = "=27.0.0"
    Cargo.lock                 # committed, offline-buildable
    src/lib.rs                 # protocol engine (shared by CLI + tests)
    src/main.rs                # CLI: --version, discover, invoke, bench
    src/wasm.rs                # wasmtime 27 engine, imports validation, fuel/epoch/memory
    src/sidecar.rs             # JSON-RPC stdio client, callback handling, kill-on-timeout
    src/receipt.rs             # CommandReceipt + seal + canonical_json
    src/budget.rs              # estimate + shrink/enforce_budget
    src/policy.rs              # descriptor/policy/manifest parsing + validation
    tests/*.rs                 # host unit tests (timeouts, stdin, chain, lifecycle, bench reuse)
    target/debug/gkh-adapter-host
  adapters/
    python_gitops/
      adapter.py               # JSON-RPC stdio; imports gitops plugin via venv
      descriptor.json          # command: ["../../../grounded-kernel/.venv/bin/python","adapter.py"]
    node_gitops/
      adapter.mjs              # JSON-RPC stdio; no child_process/fs/net imports
      descriptor.json          # command: ["node","adapter.mjs"]
    rust_gitops/
      Cargo.toml               # crate-type ["cdylib"], panic = "abort", no external deps
      src/lib.rs               # exports alloc/dealloc/gkh_manifest/gkh_init/gkh_call
      descriptor.json          # module: "target/wasm32-unknown-unknown/release/gkh_gitops.wasm"
      target/wasm32-unknown-unknown/release/gkh_gitops.wasm
  policies/
    workspace-root.json        # optional manual-smoke policy: workspace "../../" (repo root)
    ...                        # conformance runner writes its own temp policies with absolute workspace
  conformance/
    CASES.md                   # normative case list (architect)
    run_conformance.py         # stdlib-only runner (system python3, 3.9+)
    last_run.json              # machine-readable report from the last real run
    fixtures/
      bad_argv/ bad_cwd/ two_exec/ denied_exec/ overreach_limit/
      slow_sidecar/ forbidden_import/ infinite_loop/ ...
```

Path resolution reminders (normative, see PROTOCOL.md §2.1–2.2): descriptor
`module`, `source_paths`, and `command` elements containing `/` resolve against
the descriptor file's directory; the sidecar's own process cwd is the
descriptor directory; policy `workspace` (if relative) resolves against the
policy file's directory. `node` and `git` are bare-name PATH lookups.

---

## Build and run

All Rust builds must be **offline** (`--offline`). wasmtime is pinned to
`=27.0.0` (present in the cargo cache; wasmtime 47 is not available offline).

### 1. Build the host

```bash
cd phase1/host-rs
cargo build --offline
cargo test --offline
./target/debug/gkh-adapter-host --version
# gkh-adapter-host 0.1.0 (gkh-adapter/1.0)
```

### 2. Build the Rust/WASM guest

```bash
cd phase1/adapters/rust_gitops
cargo build --release --target wasm32-unknown-unknown --offline
# produces target/wasm32-unknown-unknown/release/gkh_gitops.wasm
```

### 3. Sidecars (no build step)

```bash
# Node v26.12
node --version
node phase1/adapters/node_gitops/adapter.mjs   # waits on stdin; Ctrl-D exits

# Python control adapter uses the existing plugin and venv (Python 3.15)
grounded-kernel/.venv/bin/python -c \
  "import sys; sys.path.insert(0,'grounded-kernel/src'); from grounded_kernel.plugins import gitops; print(gitops.VERBS['git_status'])"
grounded-kernel/.venv/bin/python phase1/adapters/python_gitops/adapter.py
```

### 4. Smoke test the host (manual, from repo root)

Conformance policies must have an absolute `workspace` (or a workspace path
relative to the policy file). For a quick manual run, create a temp policy:

```bash
mkdir -p /tmp/gkh-p1-ws && git -C /tmp/gkh-p1-ws init -b main >/dev/null 2>&1 || true
cat > /tmp/gkh-p1-policy.json <<'EOF'
{"protocol_version":"gkh-adapter/1.0","workspace":"/tmp/gkh-p1-ws",
 "permissions":{"exec":["git"],"fs_read":[],"fs_write":[],"network":[]},
 "limits":{"init_timeout_ms":2000,"invoke_timeout_ms":10000,"exec_timeout_ms":5000,
           "max_output_bytes":1048576,"wasm_fuel":50000000,"wasm_memory_bytes":16777216},
 "allowed_verbs":["git_status"]}
EOF

H=phase1/host-rs/target/debug/gkh-adapter-host
for D in phase1/adapters/python_gitops/descriptor.json \
         phase1/adapters/node_gitops/descriptor.json \
         phase1/adapters/rust_gitops/descriptor.json; do
  "$H" discover --adapter "$D" --policy /tmp/gkh-p1-policy.json
  "$H" invoke   --adapter "$D" --policy /tmp/gkh-p1-policy.json \
      --verb git_status --args '{"path":"."}' --budget 400
  "$H" bench    --adapter "$D" --policy /tmp/gkh-p1-policy.json \
      --verb git_status --args '{"path":"."}' --budget 400 --iterations 5
done
```

Each `invoke`/`discover` prints one canonical JSON line and exits 0 (including
structured error envelopes); exit 2 is reserved for CLI/descriptor/policy input
errors.

### 5. Conformance suite

Runner: Python 3.9 stdlib (system `python3`) so it is independent of the
adapter's Python 3.15 venv.

```bash
python3 phase1/conformance/run_conformance.py \
  --report phase1/conformance/last_run.json
```

The runner builds fixtures under the OS temp dir, sets
`GIT_CEILING_DIRECTORIES` so non-git tests cannot see an enclosing repo, runs
`CASES.md` §A–H against all three adapters, recomputes every receipt seal and
hash chain before normalizing volatile fields, runs `cargo test --offline` for
host unit cases (`CASES.md` §D/§E/§G), and runs the static WASM-import and
sidecar source audits. It must not modify `grounded-kernel/` or commit
anything.

---

## Intentional differences from the Python GKH oracle (all documented in PROTOCOL.md)

1. **Budget estimate encoding:** protocol v1 estimates with compact canonical
   JSON (`len(canonical_json(payload)) // 4`) instead of Python
   `json.dumps(payload)` with default spaced separators. Shrink algorithm and
   marker semantics are otherwise the same; `estimate_method` wording differs.
2. **`git_status` path errors:** nonexistent path returns structured
   `PATH_NOT_FOUND` before invoking the adapter, rather than the oracle's
   missing-cwd `KernelError`; paths escaping the workspace are
   `PATH_OUTSIDE_WORKSPACE`; the `path` argument is canonicalized by the host
   and passed to adapters as an absolute path.
3. **Envelope shape:** protocol envelopes are flat (`payload` at top level,
   `ok` boolean, `provenance` with `commands`, `events`, `timestamp`,
   `workspace`, `adapter`) rather than GKH's `Response.to_dict()`; receipt
   fields and seal algorithm are byte-identical to GKH.
4. **Provenance additions:** `events` (denials), `workspace`, `adapter` and
   per-response chain reset. GKH's `dbs`/`git_head` are not included in v1.
5. **Host exec environment:** inherited environment with `LC_ALL=C`,
   `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0` for deterministic output.

---

## Security caveats (honest limits)

- **Host-enforced, adapter-independent guarantees:** every external process is
  brokered by the host with direct argv (no shell), `argv[0]` exact-basename
  allowlist from policy, cwd canonicalized inside the workspace, per-command
  timeout with process-group kill, bounded output capture, and sealed receipts
  created/owned by the host. Manifest permission/limit requests must be a
  subset of policy. Budget, truncation, provenance and error envelopes are
  host-assembled. Adapters cannot mint receipts.
- **WASM guest:** no WASI, no filesystem/network/process imports; only the four
  `gkh.*` imports; fuel, memory size and wall-clock epoch limits; import list
  is verified at load and audited statically by the runner.
- **Sidecars are cooperative, not sandboxed.** Python/Node processes run with
  the user's OS privileges and *could* import `subprocess`/`fs`/`net` and
  bypass the host. Phase 1 mitigates with static source audits (no banned APIs
  in production adapter sources) and by passing the workspace only through
  host-controlled args/callbacks. Reports must say "audited cooperative
  sidecar", never "sandboxed sidecar". OS sandboxing (seccomp/landlock,
  containers, namespaces) is out of scope for this spike.
- **Python control adapter** loads the real `gitops.py` plugin; only
  `git_status` is exposed. The plugin itself performs no subprocess/network/fs
  calls outside its `ctx.run`/`ctx.respond` hooks, which the adapter wires to
  host/exec and the host envelope.
- **Output cap limitation:** `max_output_bytes` keeps the first N bytes of each
  stream (draining the rest) and adds no marker; receipts remain honest about
  what was captured. Phase 1 default 1 MiB avoids hitting this in normal tests.
- Sidecar process cwd is the descriptor directory; adapters must not treat it
  as the workspace.

---

## Phase 1 (G1) deliverables and gate

Deliverables (implementer outputs plus this spec):

1. Protocol spec (`PROTOCOL.md`), WIT (`wit/adapter.wit`), JSON schemas
   (`schemas/`), conformance cases (`CASES.md`) — **delivered here**.
2. Working host binary built offline with wasmtime `=27.0.0`.
3. Three working adapters: Python control adapter reusing `gitops.git_status`,
   Node sidecar, Rust/WASM guest (reproducible offline build, descriptors).
4. Conformance runner and fixtures implementing `CASES.md`, plus report
   `phase1/conformance/last_run.json` from a real run.
5. Security test report covering WASM imports/no-WASI, sidecar source audit,
   denial/timeout/cancellation behavior, and the cooperative-sidecar caveat.
6. Overhead measurements from `bench` (manifest/init/invoke latency, manifest
   and discovery token sizes) compared to direct Python plugin invocation as
   baseline, recorded in the Phase 1 report/receipt.

G1 gate (all must hold):

- All three implementations pass shared conformance and security tests
  (`CASES.md` §A–H); normalized `git_status` envelopes are identical on clean,
  dirty, non-git, denied, unknown-verb, invalid-args and budget-truncation
  cases.
- Receipt fidelity is equivalent: valid seals, correct `prev_sha256` chain,
  full `stdout` preserved on receipts even when model-facing payload is
  truncated; denials create events not receipts.
- No unprompted direct subprocess path exists in the WASM guest (verified by
  import list/audit) and production sidecar sources pass the static audit;
  documentation states sidecars are cooperative unless OS-sandboxed.
- Protocol overhead is measured and judged acceptable relative to the direct
  Python plugin baseline; if host brokering/permission enforcement proves
  unreliable, revise the protocol or reject the transport before Phase 2.
- Nothing committed/pushed and `grounded-kernel` submodule untouched by the
  Phase 1 work.
