"""Phase 1 real Rust host tests and adapter conformance runner."""

from __future__ import annotations

import json
from pathlib import Path

from conftest import REPO_ROOT, require_executable, require_path, run_command

PHASE1 = REPO_ROOT / "phase1"
HOST_RS = PHASE1 / "host-rs"
VENV_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"


def test_phase1_host_cargo_tests():
    cargo = require_executable("cargo")
    result = run_command(
        [cargo, "test", "--locked", "--offline"],
        cwd=HOST_RS,
        timeout=600,
    )
    result.assert_ok("phase1 cargo test")
    assert "test result: ok" in result.stdout, result.diagnostics()


def test_phase1_conformance_runner(tmp_path):
    python = require_executable("python3")
    cargo = require_executable("cargo")
    require_executable("node")
    require_path(HOST_RS / "Cargo.toml", "phase1 host-rs manifest")
    require_path(VENV_PYTHON, "grounded-kernel submodule virtualenv python")
    require_path(PHASE1 / "conformance" / "run_conformance.py", "phase1 conformance runner")

    report = tmp_path / "phase1-conformance.json"
    txt = tmp_path / "phase1-conformance.txt"
    result = run_command(
        [
            python,
            str(PHASE1 / "conformance" / "run_conformance.py"),
            "--report",
            str(report),
            "--txt-report",
            str(txt),
        ],
        cwd=REPO_ROOT,
        timeout=900,
    )
    result.assert_ok("phase1 conformance")
    assert report.is_file(), result.diagnostics()
    assert txt.is_file(), result.diagnostics()

    data = json.loads(report.read_text(encoding="utf-8"))
    summary = data["summary"]
    assert summary["failed"] == 0, summary
    assert summary["total"] >= 40, summary
    assert summary["passed"] >= summary["total"] - summary["skipped"], summary
    # Host unit tests built into the conformance run must have executed.
    host_tests = data.get("host_unit_tests")
    assert host_tests and host_tests.get("rc") == 0, data.get("host_unit_tests")
    assert host_tests.get("tests"), host_tests
