#!/usr/bin/env python3
"""Measure frozen JS/Python prompt parity (deterministic, no model calls)."""

from __future__ import annotations

import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import prompts  # noqa: E402


def _md(report):
    lines = ["# Phase 3 prompt parity (deferred tokenizer)", ""]
    lines.append("Status: **%s** — %s" % (report["status"], report["note"]))
    lines.append("")
    lines.append("Template SHA-256: `%s`" % report["template"]["sha256"])
    lines.append("")
    lines.append("| task | JS heuristic tokens | Python heuristic tokens | delta | tolerance |")
    lines.append("| :--- | ---: | ---: | ---: | ---: |")
    for row in report["rows"]:
        lines.append("| %s | %d | %d | %d | %d |" % (
            row["task_id"], row["javascript"]["heuristic_tokens"],
            row["python"]["heuristic_tokens"], row["delta_tokens"],
            row["tolerance_tokens"]))
    lines.append("")
    lines.append("Shared template segments (excluding the language block) are "
                 "byte-identical; only `{{LANGUAGE}}` differs.")
    lines.append("")
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json-out", default=os.path.join(HERE, "prompt_parity.json"))
    parser.add_argument("--md-out", default=os.path.join(HERE, "prompt_parity.md"))
    args = parser.parse_args(argv)
    report = prompts.prompt_parity_report()
    with open(args.json_out, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2)
        fh.write("\n")
    with open(args.md_out, "w", encoding="utf-8") as fh:
        fh.write(_md(report) + "\n")
    print("prompt parity: %s (max delta %d tokens, %d/%d tasks within tolerance)"
          % (report["status"],
             max((r["delta_tokens"] for r in report["rows"]), default=0),
             sum(1 for r in report["rows"] if r["within_tolerance"]),
             len(report["rows"])))
    if report["status"] != "PASS":
        print("failed: %r" % report["failed_task_ids"], file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
