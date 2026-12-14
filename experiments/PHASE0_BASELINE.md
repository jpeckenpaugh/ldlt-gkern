# Phase 0 Baseline — Python Oracle (`grounded-kernel`)

Captured: 2026-12-14 UTC (22:20:54Z – 22:22:10Z).

This receipt records the actual, reproduced baseline of the Python oracle at the pinned
submodule commit. It is a raw record: the full unittest gate **did not pass** in this
environment. No claims here go beyond the captured logs.

## 1. Revisions and worktree state

| Item | Value |
|---|---|
| Parent repo HEAD | `ce46e4e181c1f78c11b1e6036777370f24c18a66` |
| Submodule path | `grounded-kernel` |
| Submodule HEAD | `d147e8fc9b4e7b81fe915636bb87f88753635bd8` (`heads/master`) |
| Submodule tracked changes after runs | none (`git diff --check` clean, `git status --porcelain` empty) |
| Parent tracked changes after runs | none; only untracked files under assigned `experiments/` paths |

**Git status before runs (captured 2026-12-14T22:20:54Z):**
- Submodule: clean.
- Parent: clean tracked tree; only `?? experiments/runs/phase0-baseline/logs/pre_status.txt` (this run's own log created immediately before capture).
- Raw log: `experiments/runs/phase0-baseline/logs/pre_status.txt`.

**Git status after runs (2026-12-14T22:22:10Z):**
- Submodule tracked tree: clean.
- Parent: only untracked logs under `experiments/runs/phase0-baseline/logs/` (plus `baseline.json` and this file authored afterward).
- Submodule ignored artifacts created by the test run: `grounded-kernel/.gkh/campaigns/default_session/evaluation.json` (`.gkh/` is gitignored and absent from the initial directory listing; left in place because it is ignored and outside tracked files).
- Outside-repo side effect: tests wrote/updated `~/.gkh/training-corpus/v1/*.jsonl`.

## 2. Toolchain / environment

| Item | Value |
|---|---|
| OS | macOS 27.0.1 (build 26A434), kernel `Darwin 27.0.0 arm64` |
| Arch | arm64 |
| Python | 3.15.0 (`main, Oct 14 2026`), `Clang 23.1.3`, `macOS-27.0.1-arm64-arm-64bit-Mach-O` |
| Interpreter | `grounded-kernel/.venv/bin/python` |
| uv | `uv 0.13.1 (62faed335 2026-10-13 aarch64-apple-darwin)` |
| git | `git version 2.54.0 (Apple Git-157)` |
| venv pytest | `pytest 9.1.1` |
| Shell | `/bin/bash` (macOS bash 3.2; `mapfile` unavailable) |
| `magellan` CLI | **MISSING** from PATH |
| `atheneum` CLI | **MISSING** from PATH |
| `python` on PATH | **MISSING** (`/usr/bin/python3` exists; venv has `.venv/bin/python`) |
| `~/.magellan` DB dir | **does not exist** |
| `llama-server` | `/opt/homebrew/bin/llama-server` installed, but endpoint `http://127.0.0.1:8080` refused connection during tests |
| `cargo` / `rustc` | present under `~/.cargo/bin` |

All commands were run from `/Users/jarad/git/ldlt-gkern/grounded-kernel` using
`.venv/bin/python` as required.

## 3. Commands and results

### 3.1 Banned-pattern lint — PASS

```sh
cd grounded-kernel
.venv/bin/python scripts/banned_patterns_lint.py
```

- Exit code: `0`
- Duration: <1s (0s at 1-second resolution)
- Log: `experiments/runs/phase0-baseline/logs/banned_patterns_lint.log`
- Log SHA-256: `14104ecbdd41af729817babfccb6e6ea2c8a0799166ae55dc481221edc223885`
- Output:

```
✅ [BANNED-PATTERN LINT] Scanned 82 production source files — 0 violations.
```

### 3.2 Full unittest gate — FAILED

```sh
cd grounded-kernel
.venv/bin/python -m unittest discover -s tests
```

- Start: `2026-12-14T22:20:59Z`; end: `2026-12-14T22:21:45Z`
- Wall duration: 46s (unittest reported `45.116s`)
- Exit code: `1`
- Log: `experiments/runs/phase0-baseline/logs/unittest_full.log`
- Log SHA-256: `d9201cd9b159ec922d4d9aaebe24a2e29c80c8c3a9e2f430550b6ef1b2ae803a`

Summary lines:

```
Ran 938 tests in 45.116s

FAILED (failures=9, errors=104, skipped=120)
```

| Metric | Count |
|---|---|
| Ran | 938 |
| Skipped | 120 |
| Failures | 9 |
| Errors | 104 |
| Passed (derived: ran − skipped − failures − errors) | 705 |

## 4. Pre-existing / environment-dependent non-passes

Every failure and error in the log was classified from its traceback. None of the
non-passes were caused by altering tracked source; the only mutation to the repo was
creating untracked baseline logs.

### Errors (104) — all one cause
- **Missing magellan/atheneum code-index DB (104/104):**
  `grounded_kernel.errors.KernelError: no unified code-index DB for project 'magellan'` (or `'grounded-kernel'`) `at ~/.magellan/...; Available projects: (none)`.
  The `magellan`/`atheneum` CLIs are not installed/on PATH and `~/.magellan` does not exist. Affected suites include `test_ab_eval`, `test_audit`, `test_audit_fixes`, `test_ledger`, `test_skills`, `test_spawn`, `test_scaffold_git_ci`, `test_registry`, `test_repomap`, and others that call `connect(...)`.

### Failures (9)
| Count | Test(s) | Cause |
|---|---|---|
| 5 | `test_verify_wiring_script.TestVerifyWiringScript` (all 5 tests) | macOS ships bash 3.2: `scripts/verify-wiring.sh: line 33: mapfile: command not found` (exit 127) |
| 2 | `test_driver` `test_auto_observe_bare_verb_call` (both classes) | `required CLI not found on PATH: 'magellan'` |
| 1 | `integration.test_pipeline_e2e.TestPipelineE2E.test_full_pipeline_mock_execution` | `verify_cmd="python gate.py"` fails because `python` is not on PATH; QA verdict FAIL instead of PASS |
| 1 | `test_registry.TestRepoRegistry.test_multi_repo_cwd_isolation` | macOS `/var` vs `/private/var` symlink path mismatch in asserted receipt path |

### Skips (120)
Recorded from the unittest summary (`skipped=120`). Not individually enumerated in this
baseline; the log shows environment/optional-path skips (e.g., live LLM/network paths
reporting honest UNAVAILABLE, endpoint `http://127.0.0.1:8080` unreachable). These are
pre-existing/environment-dependent for this host.

## 5. Comparison with documented changelog claims

The unreleased top entry in `grounded-kernel/CHANGELOG.md` claims:
- `uv run python -m unittest discover -s tests` → `Ran 828 tests in 323.714s / OK (skipped=1)`
- `python scripts/banned_patterns_lint.py` → `Scanned 90 production source files — 0 violations`

Observed baseline at submodule `d147e8fc...`:
- Lint passes with **82** production source files scanned (not 90), 0 violations.
- Full suite discovered **938** tests (not 828), with **120 skips**, **9 failures**, and **104 errors** — not `OK`.
- Duration was 45.116s, shorter because many tests errored early rather than completing.

The discrepancies are consistent with environment prerequisites absent on this host
(`magellan`/`atheneum` CLIs and `~/.magellan` DB, `python` executable on PATH,
bash ≥4 `mapfile`) and/or a different test/source inventory than the changelog receipt.
No attempt was made to install dependencies or modify the oracle to force green.

## 6. Reproduce

From `/Users/jarad/git/ldlt-gkern`:

```sh
mkdir -p experiments/runs/phase0-baseline/logs
(cd grounded-kernel && .venv/bin/python scripts/banned_patterns_lint.py) \
  > experiments/runs/phase0-baseline/logs/banned_patterns_lint.log 2>&1
(cd grounded-kernel && .venv/bin/python -m unittest discover -s tests) \
  > experiments/runs/phase0-baseline/logs/unittest_full.log 2>&1
```

To reproduce the green condition documented upstream, the host needs at minimum:
`magellan`/`atheneum` CLIs with a built `~/.magellan` index DB, a `python` executable
on PATH (or adjusted test invocation), and a bash ≥4 shell providing `mapfile`; the
`/var` symlink mismatch is macOS-specific.

## 7. Explicitly not run / unavailable

- Optional focused wiring tier (`tests/wiring/`) — not run; full suite was primary.
- `python3 -m compileall` — not run.
- Rust rebuild/toolchain checks — out of scope for this Python-oracle baseline.
- No git commit/fetch/push/remote changes were made.
