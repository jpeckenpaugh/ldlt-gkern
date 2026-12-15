"""Phase 2 core/bridge parity checks via the real offline CI gate script."""

from __future__ import annotations

import json

from conftest import REPO_ROOT, require_executable, require_path, run_command

PHASE2 = REPO_ROOT / "phase2"
REPORTS = PHASE2 / "parity" / "reports"


def test_phase2_ci_gates(workspace_snapshot, tmp_path):
    require_executable("bash")
    require_executable("cargo")
    require_path(
        REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python",
        "grounded-kernel submodule virtualenv python",
    )
    require_path(PHASE2 / "ci" / "check_phase2.sh", "phase2 CI script")
    require_path(REPO_ROOT / "phase2" / "core-rs" / "Cargo.toml", "phase2 Rust core")

    workspace_snapshot([REPORTS])

    result = run_command(
        ["bash", str(PHASE2 / "ci" / "check_phase2.sh")],
        cwd=REPO_ROOT,
        timeout=1800,
    )
    result.assert_ok("phase2 CI gates")

    out = result.stdout
    assert "CI SUMMARY total=15 passed=15 failed=0" in out, result.diagnostics()
    assert "ALL PHASE 2 CI GATES PASSED" in out, result.diagnostics()

    report = json.loads((REPORTS / "last_run.json").read_text(encoding="utf-8"))
    # Parity harness summary must be real and complete (34 scenarios passing).
    summary = report.get("summary") or report.get("totals") or {}
    total = summary.get("total", summary.get("scenarios_total"))
    passed = summary.get("passed", summary.get("scenarios_passed"))
    failed = summary.get("failed", summary.get("scenarios_failed"))
    assert total and total >= 34, report.keys()
    assert failed == 0, summary
    assert passed == total, summary
    assert (REPORTS / "last_run.md").is_file()
    assert (REPORTS / "oracle_selfcheck.json").is_file()
