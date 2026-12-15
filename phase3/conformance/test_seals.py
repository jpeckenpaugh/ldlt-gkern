#!/usr/bin/env python3
"""Regression tests for reconciled Phase 2 receipt semantics.

Stdlib unittest only. Run:
    /usr/bin/python3 phase3/conformance/test_seals.py -v
"""

from __future__ import annotations

import copy
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

from gkh_conformance import normalize, seals  # noqa: E402


def receipt(argv, stdout=""):
    return {
        "argv": list(argv),
        "cwd": "/tmp/scenario/ws",
        "returncode": 0,
        "stdout": stdout,
        "stderr": "",
        "started_at": "2026-01-01T00:00:00+00:00",
        "duration_ms": 1,
        "timed_out": False,
        "stdin": "",
        "sha256": "",
        "prev_sha256": "",
    }


def sealed(receipt_obj):
    copy = dict(receipt_obj)
    copy["sha256"] = seals.recompute_seal(copy, "")
    copy["prev_sha256"] = ""
    return copy


def response(*receipts):
    return {"verb": "test", "payload": {}, "provenance": {"commands": list(receipts)}}


def execute_step(commands):
    step = {
        "kind": "execute",
        "responses": [response(*commands)],
        "receipts": [],
    }
    step["receipts"] = seals.expected_step_receipts(step)
    return step


class ReceiptSealTests(unittest.TestCase):
    def test_unsealed_in_process_receipt_is_valid(self):
        r = receipt(["read", "a.py", "--lines=1-2"], "read 2 lines")
        ok, errors = seals.verify_receipt(r)
        self.assertTrue(ok, errors)
        self.assertTrue(seals.is_unsealed(r))

    def test_sealed_receipt_recomputes(self):
        r = sealed(receipt(["exec", "sh", "x"], "ok"))
        ok, errors = seals.verify_receipt(r)
        self.assertTrue(ok, errors)
        self.assertFalse(seals.is_unsealed(r))

    def test_empty_sha_with_nonempty_prev_is_invalid(self):
        r = receipt(["read", "a"])
        r["prev_sha256"] = "a" * 64
        ok, errors = seals.verify_receipt(r)
        self.assertFalse(ok)
        self.assertTrue(any("prev_sha256" in e for e in errors), errors)

    def test_tampered_sealed_receipt_is_invalid(self):
        r = sealed(receipt(["exec", "sh", "x"], "ok"))
        r["stdout"] = "tampered"
        ok, _ = seals.verify_receipt(r)
        self.assertFalse(ok)

    def test_mixed_sealed_and_unsealed_step_copies(self):
        open_r = receipt(["read", "a.py"], "read")
        exec_r = sealed(receipt(["exec", "sh", "-c", "true"], ""))
        step = execute_step([open_r, exec_r])
        self.assertEqual(len(step["receipts"]), 2)
        self.assertEqual(step["receipts"][0], sealed(open_r))
        self.assertEqual(step["receipts"][1], exec_r)
        ok, errors = seals.verify_step_receipts(step)
        self.assertTrue(ok, errors)
        # Responses stay exact Phase 2 (unsealed stays unsealed, sealed stays).
        self.assertEqual(step["responses"][0]["provenance"]["commands"][0],
                         open_r)
        self.assertEqual(step["responses"][0]["provenance"]["commands"][1],
                         exec_r)

    def test_distinct_empty_receipts_are_distinct(self):
        r1 = receipt(["read", "a"], "a")
        r2 = receipt(["read", "b"], "b")
        self.assertNotEqual(sealed(r1)["sha256"], sealed(r2)["sha256"])
        step = execute_step([r1, r2])
        self.assertEqual(len(step["receipts"]), 2)
        self.assertEqual(len({r["sha256"] for r in step["receipts"]}), 2)
        ok, errors = seals.verify_step_receipts(step)
        self.assertTrue(ok, errors)

    def test_dedup_by_sealed_sha_first_occurrence(self):
        r1 = receipt(["read", "same"], "same")
        step = {
            "kind": "execute",
            "responses": [response(r1), response(copy.deepcopy(r1))],
        }
        expected = seals.expected_step_receipts(step)
        self.assertEqual(len(expected), 1)
        step["receipts"] = expected
        ok, errors = seals.verify_step_receipts(step)
        self.assertTrue(ok, errors)

    def test_step_receipt_mismatch_detected(self):
        step = execute_step([receipt(["read", "a"], "a")])
        step["receipts"][0]["stdout"] = "tampered"
        ok, errors = seals.verify_step_receipts(step)
        self.assertFalse(ok)
        self.assertTrue(any("not the sealed" in e for e in errors), errors)

    def test_unsealed_step_audit_copy_rejected(self):
        step = execute_step([receipt(["read", "a"], "a")])
        step["receipts"][0]["sha256"] = ""
        step["receipts"][0]["prev_sha256"] = ""
        ok, errors = seals.verify_step_receipts(step)
        self.assertFalse(ok)
        self.assertTrue(any("unsealed" in e for e in errors), errors)

    def test_normalization_keeps_unsealed_and_masks_validated_seals(self):
        open_r = receipt(["read", "a"])
        exec_r = sealed(receipt(["exec", "sh", "x"]))
        value = normalize.normalize_value(
            {"responses": [response(open_r, exec_r)]}, [])
        cmds = value["responses"][0]["provenance"]["commands"]
        self.assertEqual(cmds[0]["sha256"], "")
        self.assertEqual(cmds[0]["prev_sha256"], "")
        self.assertEqual(cmds[1]["sha256"], "<SHA256>")
        self.assertEqual(cmds[1]["prev_sha256"], "")


if __name__ == "__main__":
    unittest.main()
