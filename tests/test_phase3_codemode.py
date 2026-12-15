"""Phase 3 code-mode conformance/security checks via the real offline CI script."""

from __future__ import annotations

import json
from pathlib import Path

from conftest import REPO_ROOT, require_executable, require_path, run_command

PHASE3 = REPO_ROOT / "phase3"


def test_phase3_ci_gates(workspace_snapshot):
    python3 = require_executable("python3")
    require_path(Path("/usr/bin/python3"), "phase3 CI uses /usr/bin/python3")
    require_executable("bash")
    require_executable("cargo")
    require_executable("node")
    require_path(
        REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python",
        "grounded-kernel submodule virtualenv python",
    )
    require_path(PHASE3 / "ci" / "check_phase3.sh", "phase3 CI script")

    snapshot_targets = [
        PHASE3 / "ci" / "last_run.txt",
        PHASE3 / "conformance" / "reports",
        PHASE3 / "eval" / "last_run.json",
        PHASE3 / "eval" / "prompt_parity.json",
        PHASE3 / "eval" / "prompt_parity.md",
        PHASE3 / "measurements" / "latest.json",
        PHASE3 / "measurements" / "latest.md",
    ]
    workspace_snapshot(snapshot_targets)

    result = run_command(
        ["bash", str(PHASE3 / "ci" / "check_phase3.sh")],
        cwd=REPO_ROOT,
        timeout=1800,
    )
    # Exit 2 means PENDING (unavailable environment), which is not a pass.
    assert result.returncode == 0, result.diagnostics()
    result.assert_ok("phase3 CI gates")

    out = result.stdout
    assert "RESULT: PASS" in out, result.diagnostics()
    assert "FAIL" not in "\n".join(
        line for line in out.splitlines() if line.strip().endswith("FAIL")
        or " FAIL " in line
    ), result.diagnostics()

    report = json.loads(
        (PHASE3 / "conformance" / "reports" / "last_run.json").read_text(encoding="utf-8")
    )
    totals = report["totals"]
    assert totals["passed"] == 58, totals
    assert totals["failed"] == 0, totals
    assert totals["pending"] == 0, totals
