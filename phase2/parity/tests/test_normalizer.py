"""Tests for phase2/parity/normalizer.py (stdlib unittest, system python3)."""

from __future__ import annotations

import copy
import json
import os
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
import normalizer  # noqa: E402
import schema_check  # noqa: E402

ORACLE_PYTHON = REPO_ROOT / "grounded-kernel" / ".venv" / "bin" / "python"
ORACLE_RUNNER = PARITY_DIR / "oracle_runner.py"
SCENARIO_DIR = PARITY_DIR / "scenarios"
SCHEMA_DIR = REPO_ROOT / "phase2" / "schemas"


def _run_oracle(scenario_id: str, output_path: Path) -> dict:
    scenario_path = SCENARIO_DIR / f"{scenario_id}.json"
    proc = subprocess.run(
        [
            str(ORACLE_PYTHON),
            str(ORACLE_RUNNER),
            "--input",
            str(scenario_path),
            "--output",
            str(output_path),
        ],
        capture_output=True,
        text=True,
        cwd=str(REPO_ROOT),
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"oracle_runner failed for {scenario_id} rc={proc.returncode}: {proc.stderr}"
        )
    return json.loads(output_path.read_text(encoding="utf-8"))


def _fixed_receipt(**overrides):
    receipt = {
        "argv": ["probe", "--flag", "é—😀"],
        "cwd": "/fixture/cwd",
        "returncode": 3,
        "stdout": "ok\nline\t\"q\" \\ end",
        "stderr": "err 😀",
        "started_at": "2026-01-01T00:00:00+00:00",
        "duration_ms": 7,
        "timed_out": False,
        "stdin": "in\nput",
        "sha256": "",
        "prev_sha256": "",
    }
    receipt.update(overrides)
    return receipt


class CanonicalAndSealTests(unittest.TestCase):
    def test_canonical_escaping_matches_python_contract(self):
        value = {"b": "é—😀", "a": "\x01\n\t/"}
        expected = '{"a":"\\u0001\\n\\t/","b":"\\u00e9\\u2014\\ud83d\\ude00"}'
        self.assertEqual(normalizer.canonical_json(value), expected)
        # Same as Python json.dumps with contract flags, independent of oracle.
        self.assertEqual(
            normalizer.canonical_json(value),
            json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True),
        )

    def test_recompute_seal_known_hash_and_tamper(self):
        receipt = _fixed_receipt()
        sealed = normalizer.recompute_receipt_seal(receipt)
        self.assertEqual(
            sealed,
            "42dfc5062418759ccc243ac892da262cb7a8bacf0bf88381429dc9ebc5f52c9f",
        )
        tampered = _fixed_receipt(stdout="changed")
        self.assertNotEqual(normalizer.recompute_receipt_seal(tampered), sealed)
        # prev_sha256 participates in the body hash
        with_prev = _fixed_receipt(prev_sha256="a" * 64)
        self.assertNotEqual(normalizer.recompute_receipt_seal(with_prev), sealed)

    def test_compute_entry_hash_exclusions(self):
        entry = {
            "session_id": "s",
            "sequence": 0,
            "timestamp": "2026-01-01T00:00:00+00:00",
            "kind": "claim",
            "verdict": None,
            "payload": {"msg": "hi"},
            "receipt_hashes": [],
            "prev_hash": "0" * 64,
        }
        base = normalizer.compute_entry_hash(entry)
        noisy = copy.deepcopy(entry)
        noisy["entry_hash"] = "stale"
        noisy["payload_full"] = {"huge": True}
        noisy["receipts"] = [{"x": 1}]
        self.assertEqual(normalizer.compute_entry_hash(noisy), base)
        noisy["payload"] = {"msg": "bye"}
        self.assertNotEqual(normalizer.compute_entry_hash(noisy), base)


class RealOracleSealTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.tmpdir = Path(cls.tmp.name)
        cls.raw = {}
        for sid in (
            "receipts_seal_chain",
            "receipts_run_success_stdin_exit",
            "ledger_append_verify_local_first_digest",
            "plugin_ci_pass_fail_logs",
            "context_compile_full_vs_pruned",
        ):
            cls.raw[sid] = _run_oracle(sid, cls.tmpdir / f"{sid}.json")
        cls.scenarios = {
            sid: json.loads((SCENARIO_DIR / f"{sid}.json").read_text(encoding="utf-8"))
            for sid in cls.raw
        }

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_real_oracle_results_validate_seals(self):
        for sid, raw in self.raw.items():
            result = normalizer.validate_seals(raw, self.scenarios[sid])
            self.assertEqual(
                result["invalid"], [], f"{sid} reported invalid seals"
            )
            if sid in (
                "receipts_seal_chain",
                "receipts_run_success_stdin_exit",
                "plugin_ci_pass_fail_logs",
            ):
                self.assertGreater(result["checked_hashes"], 0, sid)

    def test_real_oracle_results_match_raw_result_schema(self):
        schema = json.loads(
            (SCHEMA_DIR / "result.schema.json").read_text(encoding="utf-8")
        )
        for sid, raw in self.raw.items():
            self.assertEqual(schema_check.validate(raw, schema), [], sid)

    def test_tampered_seal_is_detected(self):
        raw = copy.deepcopy(self.raw["receipts_run_success_stdin_exit"])
        receipt = raw["operations"][0]["value"]["receipt"]
        receipt["stdout"] = "tampered"
        result = normalizer.validate_seals(
            raw, self.scenarios["receipts_run_success_stdin_exit"]
        )
        self.assertTrue(result["invalid"])
        locations = {entry["location"] for entry in result["invalid"]}
        self.assertIn("$.operations[0].value.receipt", locations)

    def test_tampered_receipt_hash_validity_is_detected(self):
        raw = copy.deepcopy(self.raw["plugin_ci_pass_fail_logs"])
        raw["operations"][0]["receipt_hash_validity"] = [False]
        result = normalizer.validate_seals(
            raw, self.scenarios["plugin_ci_pass_fail_logs"]
        )
        self.assertTrue(result["invalid"])
        reasons = {entry["reason"] for entry in result["invalid"]}
        self.assertIn(
            "receipt_hash_validity does not match recomputed seals", reasons
        )

    def test_tampered_receipt_seal_output_is_detected(self):
        raw = copy.deepcopy(self.raw["receipts_seal_chain"])
        raw["operations"][0]["value"]["sealed"]["stdout"] = "tampered"
        result = normalizer.validate_seals(
            raw, self.scenarios["receipts_seal_chain"]
        )
        self.assertTrue(result["invalid"])

    def test_empty_sha_with_nonempty_prev_is_detected(self):
        raw = copy.deepcopy(self.raw["context_compile_full_vs_pruned"])
        # This scenario has no receipts; inject a synthetic malformed response
        # receipt into a copy only for validation testing.
        raw["operations"].append(
            {
                "id": None,
                "op": "verb_status",
                "status": "ok",
                "response": {
                    "verb": "status",
                    "payload": {},
                    "token_estimate": 0,
                    "estimate_method": "",
                    "budget": 400,
                    "truncated": False,
                    "provenance": {
                        "commands": [_fixed_receipt(prev_sha256="a" * 64)],
                        "timestamp": "x",
                        "dbs": {},
                        "git_head": None,
                    },
                },
                "response_ok": True,
                "response_repr": "",
                "response_str": "",
                "receipt_hash_validity": [None],
            }
        )
        result = normalizer.validate_seals(raw, self.scenarios["context_compile_full_vs_pruned"])
        self.assertTrue(result["invalid"])
        reasons = {entry["reason"] for entry in result["invalid"]}
        self.assertIn("empty sha256 receipt has non-empty prev_sha256", reasons)

    def test_receipt_seal_prev_arg_validated_with_scenario(self):
        raw = copy.deepcopy(self.raw["receipts_seal_chain"])
        sealed = raw["operations"][1]["value"]["sealed"]
        sealed["prev_sha256"] = "b" * 64
        # Keep the seal hash consistent so only the prev-arg check can fail.
        sealed["sha256"] = normalizer.recompute_receipt_seal(sealed)
        raw["operations"][1]["value"]["hash_valid"] = True
        result = normalizer.validate_seals(
            raw, self.scenarios["receipts_seal_chain"]
        )
        self.assertTrue(result["invalid"])
        reasons = {entry["reason"] for entry in result["invalid"]}
        self.assertIn("sealed prev_sha256 does not equal receipt_seal arg", reasons)

    def test_ledger_diagnostics_pass_and_digest(self):
        raw = self.raw["ledger_append_verify_local_first_digest"]
        diag = normalizer.ledger_diagnostics(raw)
        self.assertTrue(diag["all_chain_ok"])
        journal = diag["journals"]["conf_session.jsonl"]
        self.assertTrue(journal["sequence_ok"])
        self.assertTrue(journal["linkage_ok"])
        self.assertTrue(journal["hash_ok"])
        self.assertTrue(journal["digest_ok"])
        self.assertEqual(journal["digest_checked"], 1)


class NormalizationTests(unittest.TestCase):
    def _fake_result(self):
        return {
            "schema_version": "gkh-result/1.0",
            "scenario_id": "x",
            "session": {
                "workspace_name": "ws",
                "project": "ws",
                "session_id": "ws-session",
                "cwd": "/tmp/gkh-phase2-abc/ws",
                "atheneum_db": "/tmp/gkh-phase2-abc/missing_atheneum.db",
                "git_head": None,
            },
            "operations": [
                {
                    "id": None,
                    "op": "receipt_run",
                    "status": "ok",
                    "value": {
                        "receipt": {
                            "argv": ["echo"],
                            "cwd": "/tmp/gkh-phase2-abc/ws",
                            "returncode": 0,
                            "stdout": "ok",
                            "stderr": "",
                            "started_at": "2026-01-01T00:00:00.123456+00:00",
                            "duration_ms": 12,
                            "timed_out": False,
                            "stdin": "",
                            "sha256": "a" * 64,
                            "prev_sha256": "",
                        },
                        "hash_sealed": True,
                        "hash_valid": True,
                    },
                },
                {
                    "id": None,
                    "op": "response_make",
                    "status": "ok",
                    "response": {
                        "verb": "demo",
                        "payload": {},
                        "token_estimate": 0,
                        "estimate_method": "m",
                        "budget": 10,
                        "truncated": False,
                        "provenance": {
                            "commands": [
                                {
                                    "argv": ["read", "a"],
                                    "cwd": "/tmp/gkh-phase2-abc/ws",
                                    "returncode": 0,
                                    "stdout": "read",
                                    "stderr": "",
                                    "started_at": "2026-01-01T00:00:01+00:00",
                                    "duration_ms": 1,
                                    "timed_out": False,
                                    "stdin": "",
                                    "sha256": "",
                                    "prev_sha256": "",
                                }
                            ],
                            "timestamp": "2026-01-01T00:00:02+00:00",
                            "dbs": {"atheneum": "/tmp/gkh-phase2-abc/missing_atheneum.db"},
                            "git_head": None,
                        },
                    },
                    "response_ok": True,
                    "response_repr": "",
                    "response_str": "",
                    "receipt_hash_validity": [None],
                },
                {
                    "id": None,
                    "op": "ledger_append",
                    "status": "ok",
                    "response": {
                        "verb": "ledger_append",
                        "payload": {"entry_hash": "c" * 64},
                        "token_estimate": 1,
                        "estimate_method": "m",
                        "budget": 400,
                        "truncated": False,
                        "provenance": {
                            "commands": [],
                            "timestamp": "2026-01-01T00:00:03+00:00",
                            "dbs": {},
                            "git_head": None,
                        },
                    },
                    "response_ok": True,
                    "response_repr": "",
                    "response_str": '{"entry_hash": "' + "c" * 64 + '"}',
                    "receipt_hash_validity": [],
                },
            ],
            "snapshot": {
                "workspace_files": {},
                "sqlite_archives": {},
                "ledger_artifacts": {
                    "s.jsonl": [
                        {
                            "session_id": "s",
                            "sequence": 0,
                            "timestamp": "2026-01-01T00:00:04+00:00",
                            "prev_hash": "0" * 64,
                            "entry_hash": "d" * 64,
                            "payload": {"_digest": "e" * 64, "_bytes": 3, "_journal": "/tmp/gkh-phase2-abc/ws/.gkh/ledger/s.jsonl"},
                            "receipt_hashes": ["f" * 64],
                            "receipts": [{"sha256": "abc123", "duration_ms": 9}],
                        }
                    ]
                },
                "home_files": {
                    ".gkh/logs/ci_ws_1767225600123.log": {
                        "bytes": 1,
                        "sha256": "0" * 64,
                        "text": "x",
                    }
                },
                "temp_files": {},
                "workspace_git_head": None,
            },
        }

    def test_normalize_placeholders_and_receipts(self):
        raw = self._fake_result()
        norm = normalizer.normalize_result(raw)
        op0 = norm["operations"][0]
        self.assertEqual(op0["value"]["receipt"]["cwd"], "<TMP>/ws")
        self.assertEqual(op0["value"]["receipt"]["duration_ms"], "<DURATION>")
        self.assertEqual(op0["value"]["receipt"]["sha256"], "<SHA256>")
        self.assertEqual(op0["value"]["receipt"]["started_at"], "<TIMESTAMP>")
        op1 = norm["operations"][1]
        prov = op1["response"]["provenance"]
        self.assertEqual(prov["commands"][0]["duration_ms"], 1)
        self.assertEqual(prov["commands"][0]["sha256"], "")
        self.assertEqual(prov["dbs"]["atheneum"], "<TMP>/missing_atheneum.db")
        self.assertEqual(prov["timestamp"], "<TIMESTAMP>")
        op2 = norm["operations"][2]
        self.assertEqual(op2["response"]["payload"]["entry_hash"], "<ENTRY_HASH>")
        self.assertIn("<ENTRY_HASH>", op2["response_str"])
        self.assertNotIn("c" * 64, op2["response_str"])
        snap = norm["snapshot"]
        entry = snap["ledger_artifacts"]["s.jsonl"][0]
        self.assertEqual(entry["entry_hash"], "<ENTRY_HASH>")
        self.assertEqual(entry["prev_hash"], "<ENTRY_HASH>")
        self.assertEqual(entry["receipt_hashes"], ["f" * 64])
        self.assertEqual(entry["payload"]["_digest"], "e" * 64)
        self.assertEqual(entry["payload"]["_bytes"], 3)
        self.assertEqual(entry["payload"]["_journal"], "<TMP>/ws/.gkh/ledger/s.jsonl")
        self.assertEqual(entry["receipts"][0]["sha256"], "abc123")
        self.assertEqual(entry["receipts"][0]["duration_ms"], 9)
        self.assertEqual(entry["timestamp"], "<TIMESTAMP>")
        self.assertIn(".gkh/logs/ci_ws_<EPOCH_MS>.log", snap["home_files"])
        self.assertEqual(raw["session"]["cwd"], "/tmp/gkh-phase2-abc/ws")

    def test_normalize_os_error_and_corrupt_json_error(self):
        raw = self._fake_result()
        raw["operations"][0]["status"] = "error"
        raw["operations"][0]["error_type"] = "KernelError"
        raw["operations"][0]["error_message"] = (
            "required CLI not found on PATH: 'x' ([Errno 2] No such file or directory: '/tmp/gkh-phase2-abc/ws/x'). prefix"
        )
        raw["operations"].append(
            {
                "id": None,
                "op": "ledger_verify",
                "status": "ok",
                "response": {
                    "verb": "ledger_verify",
                    "payload": {
                        "reason": "local journal is corrupt: /tmp/gkh-phase2-abc/ws/.gkh/ledger/c.jsonl: Expecting value: line 1 column 1"
                    },
                    "token_estimate": 1,
                    "estimate_method": "m",
                    "budget": 400,
                    "truncated": False,
                    "provenance": {
                        "commands": [],
                        "timestamp": "2026-01-01T00:00:03+00:00",
                        "dbs": {},
                        "git_head": None,
                    },
                },
                "response_ok": True,
                "response_repr": "",
                "response_str": "",
                "receipt_hash_validity": [],
            }
        )
        norm = normalizer.normalize_result(raw)
        self.assertEqual(
            norm["operations"][0]["error_message"],
            "required CLI not found on PATH: 'x' (<OS_ERROR>). prefix",
        )
        self.assertEqual(
            norm["operations"][-1]["response"]["payload"]["reason"],
            "local journal is corrupt: <TMP>/ws/.gkh/ledger/c.jsonl: <JSON_ERROR>",
        )

    def test_receipt_seal_unsealed_preserved_and_sealed_normalized(self):
        raw = {
            "schema_version": "gkh-result/1.0",
            "scenario_id": "seal",
            "session": {
                "workspace_name": "ws",
                "project": "ws",
                "session_id": "ws-session",
                "cwd": "/tmp/gkh-phase2-x/ws",
                "atheneum_db": "/tmp/gkh-phase2-x/missing_atheneum.db",
                "git_head": None,
            },
            "operations": [
                {
                    "id": None,
                    "op": "receipt_seal",
                    "status": "ok",
                    "value": {
                        "unsealed": _fixed_receipt(sha256="deadbeef"),
                        "sealed": _fixed_receipt(
                            sha256="1" * 64, prev_sha256="a" * 64
                        ),
                        "hash_valid": True,
                        "deterministic": True,
                        "prev_chain_changes_hash": True,
                    },
                }
            ],
            "snapshot": {
                "workspace_files": {},
                "sqlite_archives": {},
                "ledger_artifacts": {},
                "home_files": {},
                "temp_files": {},
                "workspace_git_head": None,
            },
        }
        norm = normalizer.normalize_result(raw)
        val = norm["operations"][0]["value"]
        self.assertEqual(val["unsealed"]["sha256"], "deadbeef")
        self.assertEqual(val["unsealed"]["duration_ms"], 7)
        self.assertEqual(val["sealed"]["sha256"], "<SHA256>")
        self.assertEqual(val["sealed"]["prev_sha256"], "<SHA256>")
        self.assertEqual(val["sealed"]["duration_ms"], "<DURATION>")
        self.assertEqual(val["unsealed"]["started_at"], "<TIMESTAMP>")


class ComparisonTests(unittest.TestCase):
    def test_object_order_ignored_array_order_significant(self):
        self.assertTrue(
            normalizer.values_equal({"a": 1, "b": [2, 3]}, {"b": [2, 3], "a": 1})
        )
        self.assertFalse(
            normalizer.values_equal({"a": [1, 2]}, {"a": [2, 1]})
        )

    def test_int_vs_float_and_bool_vs_int_are_distinct(self):
        self.assertFalse(normalizer.values_equal(1, 1.0))
        self.assertFalse(normalizer.values_equal(1, True))
        self.assertTrue(normalizer.values_equal(1.0, 1.0))

    def test_mismatch_diagnostics_paths_and_previews(self):
        oracle = {"a": {"b": 1}, "list": [1, 2], "only_o": True}
        rust = {"a": {"b": 2}, "list": [1, 3], "only_r": False}
        diffs, total = normalizer.compare_results(oracle, rust, limit=25)
        self.assertEqual(total, 4)
        paths = {d["path"] for d in diffs}
        self.assertIn("$.a.b", paths)
        self.assertIn("$.list[1]", paths)
        self.assertIn("$.only_o", paths)
        self.assertIn("$.only_r", paths)
        # limit truncates stored diagnostics but keeps total count
        limited, total2 = normalizer.compare_results(oracle, rust, limit=1)
        self.assertEqual(len(limited), 1)
        self.assertEqual(total2, 4)

    def test_list_length_mismatch(self):
        diffs, total = normalizer.compare_results({"l": [1]}, {"l": [1, 2]})
        self.assertEqual(total, 1)
        self.assertEqual(diffs[0]["path"], "$.l.length")
        self.assertEqual(diffs[0]["oracle"], 1)
        self.assertEqual(diffs[0]["rust"], 2)

    def test_sqlite_rows_comparison_detects_divergence(self):
        oracle = {
            "snapshot": {
                "sqlite_archives": {
                    ".gkh/archive.db": {
                        "tables": [
                            {
                                "name": "threads_archive",
                                "columns": ["thread_id", "status"],
                                "rows": [["t1", "ARCHIVED"]],
                            }
                        ]
                    }
                }
            }
        }
        rust = copy.deepcopy(oracle)
        self.assertTrue(normalizer.values_equal(oracle, rust))
        rust["snapshot"]["sqlite_archives"][".gkh/archive.db"]["tables"][0]["rows"][0][1] = "OPEN"
        diffs, total = normalizer.compare_results(oracle, rust)
        self.assertEqual(total, 1)
        self.assertIn("sqlite_archives", diffs[0]["path"])
        self.assertEqual(diffs[0]["oracle"], "ARCHIVED")
        self.assertEqual(diffs[0]["rust"], "OPEN")


class DeterminismTests(unittest.TestCase):
    def test_two_oracle_runs_normalize_identically(self):
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            for sid in ("ledger_append_verify_local_first_digest", "plugin_ci_pass_fail_logs"):
                raw1 = _run_oracle(sid, td_path / f"{sid}-1.json")
                raw2 = _run_oracle(sid, td_path / f"{sid}-2.json")
                scenario = json.loads(
                    (SCENARIO_DIR / f"{sid}.json").read_text(encoding="utf-8")
                )
                n1 = normalizer.normalize_result(raw1, scenario)
                n2 = normalizer.normalize_result(raw2, scenario)
                diffs, total = normalizer.compare_results(n1, n2)
                self.assertEqual(total, 0, f"{sid}: {diffs[:2]}")


if __name__ == "__main__":
    unittest.main()
