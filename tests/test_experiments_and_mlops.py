"""Real MLOps / experiments harness checks (no mocks, no network)."""

from __future__ import annotations

import sys

from conftest import REPO_ROOT, require_executable, run_command


def test_experiments_unittest_discovery():
    python = require_executable("python3")
    result = run_command(
        [python, "-m", "unittest", "discover", "-s", "experiments/tests", "-v"],
        cwd=REPO_ROOT,
        timeout=120,
    )
    result.assert_ok("experiments unittest")
    assert "Ran " in result.stderr and "OK" in result.stderr, result.diagnostics()
    # Guard against accidental zero-test success.
    assert "Ran 0 tests" not in result.stderr, result.diagnostics()


def test_dev_eval_validation_script():
    python = require_executable("python3")
    result = run_command(
        [python, "experiments/dev_eval/validate_dev_eval.py"],
        cwd=REPO_ROOT,
        timeout=60,
    )
    result.assert_ok("validate_dev_eval.py")
    assert "RESULT: PASS" in result.stdout, result.diagnostics()
    assert "sealed hash matches expected" in result.stdout, result.diagnostics()


def test_root_python_can_import_experiments_manifest_tool():
    """Exercise the real manifest module from the project interpreter too."""
    result = run_command(
        [
            sys.executable,
            "-c",
            (
                "import sys; sys.path.insert(0, 'experiments/tools'); "
                "import run_manifest as rm; "
                "assert rm.validate_manifest_file('experiments/runs/phase0-baseline/manifest.json') == []; "
                "assert rm.validate_ledger('experiments/results.tsv') == []; "
                "print('manifest+ledger valid')"
            ),
        ],
        cwd=REPO_ROOT,
        timeout=60,
    )
    result.assert_ok("manifest/ledger validation")
    assert "manifest+ledger valid" in result.stdout, result.diagnostics()
