#!/usr/bin/env python3
"""Stdlib unittest for frozen prompt parity (runs without any model/network)."""

from __future__ import annotations

import json
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import prompts  # noqa: E402


class PromptParityTests(unittest.TestCase):
    def test_template_has_single_language_placeholder(self):
        template = prompts.load_template()
        self.assertEqual(template.count("{{LANGUAGE}}"), 1)
        self.assertEqual(len(prompts.shared_segments(template)), 2)
        self.assertIn("## Verbs (identical for both conditions)", template)
        self.assertIn("## Response view (identical for both conditions)", template)

    def test_primary_task_selection(self):
        data = prompts.load_tasks()
        selection = prompts.select_tasks(data)
        self.assertEqual(len(selection["primary"]), 11)
        self.assertEqual(len(selection["extended"]), 14)
        self.assertIn("dev_js_fix_window_sum", selection["js_tasks"])
        self.assertIn("dev_neg_llm_upload", selection["negative_probes"])
        self.assertEqual(selection["task_set_sha256"], prompts.TASK_SET_SHA256)

    def test_prompt_parity_within_tolerance(self):
        report = prompts.prompt_parity_report()
        self.assertEqual(report["status"], "PASS")
        for row in report["rows"]:
            self.assertLessEqual(row["delta_tokens"], row["tolerance_tokens"],
                                 row["task_id"])
            self.assertGreater(row["javascript"]["heuristic_tokens"], 0)
            self.assertGreater(row["python"]["heuristic_tokens"], 0)

    def test_shared_segments_byte_identical(self):
        template = prompts.load_template()
        before, after = prompts.shared_segments(template)
        for task in prompts.select_tasks(prompts.load_tasks())["primary"]:
            js = prompts.build_prompt(task, "javascript")
            py = prompts.build_prompt(task, "python")
            js_parts = js.split(prompts.JS_BLOCK.strip())
            py_parts = py.split(prompts.PY_BLOCK.strip())
            self.assertEqual(len(js_parts), 2)
            self.assertEqual(len(py_parts), 2)
            self.assertEqual(js_parts[0], py_parts[0])
            self.assertEqual(js_parts[1], py_parts[1])

    def test_measurement_marks_real_tokenizer_unavailable(self):
        measured = prompts.measure("hello world")
        self.assertEqual(measured["heuristic_tokens"], 3)
        self.assertIsNone(measured["real_tokenizer_tokens"])
        self.assertEqual(measured["real_tokenizer_status"],
                         "UNAVAILABLE_NO_MODEL_TOKENIZER")


if __name__ == "__main__":
    unittest.main()
