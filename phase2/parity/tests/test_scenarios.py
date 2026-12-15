"""Scenario/schema validation tests (stdlib unittest, system python3)."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
PARITY_DIR = TESTS_DIR.parent
REPO_ROOT = PARITY_DIR.parent.parent
if str(PARITY_DIR) not in sys.path:
    sys.path.insert(0, str(PARITY_DIR))
import schema_check  # noqa: E402
import run_parity  # noqa: E402

SCENARIO_DIR = PARITY_DIR / "scenarios"
SCHEMA_DIR = REPO_ROOT / "phase2" / "schemas"
ORACLE_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
ORACLE_RUNNER = PARITY_DIR / "oracle_runner.py"


class ScenarioSchemaTests(unittest.TestCase):
    def setUp(self):
        self.scenario_schema = json.loads(
            (SCHEMA_DIR / "scenario.schema.json").read_text(encoding="utf-8")
        )

    def test_all_scenarios_validate_against_schema(self):
        files = sorted(SCENARIO_DIR.glob("*.json"))
        self.assertGreaterEqual(len(files), 34)
        seen = set()
        for path in files:
            with self.subTest(scenario=path.name):
                data = json.loads(path.read_text(encoding="utf-8"))
                errors = schema_check.validate(data, self.scenario_schema)
                self.assertEqual(errors, [], f"{path.name}: {errors[:5]}")
                self.assertEqual(data["id"], path.stem)
                self.assertNotIn(data["id"], seen)
                seen.add(data["id"])

    def test_non_stretch_cases_present(self):
        expected = {
            "receipts_seal_chain",
            "receipts_run_success_stdin_exit",
            "receipts_run_timeout",
            "receipts_run_missing_exec",
            "responses_budget_truncation",
            "responses_provenance_validation",
            "context_compile_full_vs_pruned",
            "context_archive_rejected_recall_inspect",
            "context_merge_export_roundtrip",
            "context_negative_errors",
            "context_kernel_wrappers",
            "ledger_hash_contract",
            "ledger_append_verify_local_first_digest",
            "ledger_tamper_verify",
            "ledger_corrupt_gap_linkage",
            "verb_read_write_patch_edit_success",
            "verb_read_cache_saturation_negative",
            "verb_write_patch_edit_negative_containment",
            "verb_patch_edit_fuzzy_hints",
            "verb_exec_string_array_timeout_tail",
            "verb_search_hits_misses_saturation",
            "verb_status_contract",
            "verb_read_budget_truncation",
            "verb_audit_pass_claims",
            "verb_audit_banned_fail_and_diff_scope",
            "verb_audit_test_fail_claims",
            "verb_audit_inconclusive_and_validation",
            "plugin_listing_manifest_parity",
            "plugin_gitops_parity",
            "plugin_gitops_negative_budget_errors",
            "plugin_repomap_map_repo",
            "plugin_ci_pass_fail_logs",
            "plugin_errors_and_isolation",
            "full_vertical_slice_mixed",
        }
        actual = {p.stem for p in SCENARIO_DIR.glob("*.json")}
        self.assertTrue(expected <= actual, expected - actual)

    def test_schemas_parse_and_schema_check_rejects_bad_ops(self):
        for name in (
            "scenario.schema.json",
            "result.schema.json",
            "plugin-bridge.schema.json",
        ):
            json.loads((SCHEMA_DIR / name).read_text(encoding="utf-8"))
        bad = {
            "schema_version": "gkh-scenario/1.0",
            "id": "bad",
            "description": "bad",
            "session": {},
            "fixture": {},
            "operations": [{"op": "verb_audit_deliverables", "args": {"path": ".", "scan_scope": "bogus"}}],
        }
        errors = schema_check.validate(bad, self.scenario_schema)
        self.assertTrue(errors)
        # extra property rejected
        bad2 = {
            "schema_version": "gkh-scenario/1.0",
            "id": "bad2",
            "description": "bad",
            "session": {},
            "fixture": {},
            "operations": [{"op": "verb_status", "args": {"budget": 400, "extra": 1}}],
        }
        self.assertTrue(schema_check.validate(bad2, self.scenario_schema))


class OracleRunnerHarnessTests(unittest.TestCase):
    def test_invalid_scenario_exits_2(self):
        with tempfile.TemporaryDirectory() as td:
            bad_path = Path(td) / "bad.json"
            bad_path.write_text(
                json.dumps(
                    {
                        "schema_version": "gkh-scenario/1.0",
                        "id": "bad",
                        "description": "bad",
                        "session": {},
                        "fixture": {},
                        "operations": [],
                    }
                ),
                encoding="utf-8",
            )
            out_path = Path(td) / "out.json"
            proc = subprocess.run(
                [
                    str(ORACLE_PYTHON),
                    str(ORACLE_RUNNER),
                    "--input",
                    str(bad_path),
                    "--output",
                    str(out_path),
                ],
                capture_output=True,
                text=True,
                cwd=str(REPO_ROOT),
            )
            self.assertEqual(proc.returncode, 2)
            self.assertIn("schema validation failed", proc.stderr)
            self.assertFalse(out_path.exists())


class SideTmpRootTests(unittest.TestCase):
    def test_side_tmp_parents_are_distinct_and_equal_length(self):
        with tempfile.TemporaryDirectory() as td:
            dirs = run_parity.side_tmp_dirs(Path(td), 3, "some_scenario_id")
            self.assertNotEqual(dirs["oracle"], dirs["rust"])
            self.assertEqual(
                len(str(dirs["oracle"])),
                len(str(dirs["rust"])),
                "per-side TMPDIR parents must have equal path length so raw "
                "temp paths and token_estimate budget halving stay comparable",
            )
            self.assertTrue(dirs["oracle"].is_dir())
            self.assertTrue(dirs["rust"].is_dir())
            self.assertTrue(str(dirs["oracle"]).endswith("oracle-side"))
            self.assertTrue(str(dirs["rust"]).endswith("rust-side--"))


class RunParityHarnessTests(unittest.TestCase):
    def test_missing_rust_binary_is_honest_harness_error_exit_2(self):
        with tempfile.TemporaryDirectory() as td:
            report_path = Path(td) / "report.json"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(PARITY_DIR / "run_parity.py"),
                    "--scenario",
                    "receipts_seal_chain",
                    "--rust-bin",
                    str(Path(td) / "no-such-rust-bin"),
                    "--json-out",
                    str(report_path),
                ],
                capture_output=True,
                text=True,
                cwd=str(REPO_ROOT),
                timeout=60,
            )
            self.assertEqual(proc.returncode, 2, proc.stderr + proc.stdout)
            self.assertIn("harness_errors=1", proc.stdout)
            report = json.loads(report_path.read_text(encoding="utf-8"))
            self.assertEqual(report["schema_version"], "gkh-parity-report/1.0")
            self.assertEqual(report["summary"]["harness_errors"], 1)
            self.assertEqual(report["summary"]["passed"], 0)
            entry = report["scenarios"][0]
            self.assertFalse(entry["passed"])
            self.assertEqual(entry["id"], "receipts_seal_chain")
            self.assertEqual(entry["exit_codes"]["oracle"], 0)
            self.assertIsNone(entry["exit_codes"]["rust"])
            self.assertIn("failed to spawn", entry["error"])


if __name__ == "__main__":
    unittest.main()
