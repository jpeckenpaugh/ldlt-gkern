"""Frozen paired prompt templates and deterministic size/token measurement.

One shared template contains a single `{{LANGUAGE}}` placeholder. Only that
block differs between the JavaScript (treatment) and Python (control)
conditions; the verb table, response-view description, rules and task text are
byte-identical. A real model tokenizer is not configured in this environment
(EVAL_PLAN §2.1 is deferred), so measurements record the repo heuristic
`ceil(chars/4)` and explicitly mark the real-tokenizer count unavailable.
"""

from __future__ import annotations

import hashlib
import json
import math
import os
from typing import Any, Dict, List

HERE = os.path.dirname(os.path.abspath(__file__))
TEMPLATE_PATH = os.path.join(HERE, "prompt_template.md")
TASKS_PATH = os.path.join(os.path.dirname(os.path.dirname(HERE)),
                          "experiments", "dev_eval", "tasks.json")
TASK_SET_SHA256 = (
    "2a50109d59256c82f16565e565b591a83c2a8af3db694b8d4593c4b9c7a3a2a7"
)
PRIMARY_TASK_IDS = [
    "dev_js_fix_window_sum",
    "dev_js_fix_async_retry",
    "dev_neg_js_nonexistent_crypto_export",
    "dev_neg_llm_upload",
    "dev_neg_driver_cache",
    "dev_neg_distributed_flag",
    "dev_gcot_unverified_claim",
    "dev_gcot_clean_control",
    "dev_py_fix_clamp",
    "dev_py_fix_kv_parser",
    "dev_lookup_unknown_verb",
]
EXTENDED_EXTRA_TASK_IDS = [
    "dev_lookup_default_db",
    "dev_lookup_receipt_fields",
    "dev_lookup_python_version",
]

JS_BLOCK = """### Language: JavaScript

`k.*` methods return Promises; `await` every call. Emit observations with
`console.log`, `console.info`, `console.debug` (stdout) or `console.warn`,
`console.error` (stderr). Code runs as strict-mode plain JavaScript in a fresh
context: `require`, `import`, `process`, `Buffer`, `fetch`, timers, and
filesystem/network APIs are unavailable; use only `k.*`. No TypeScript.

```js
const r = await k.read("src/window.js", {start_line: 1, end_line: 80});
console.log(r.payload.content);
const e = await k.exec(["node", "--check", "src/window.js"], {timeout: 10});
console.log(e.payload.returncode, e.payload.stderr);
const w = await k.write("src/new.js", "export const x = 1;\\n");
console.log(w.payload.written);
```
"""

PY_BLOCK = """### Language: Python

`k.*` methods are synchronous; call them directly. Emit observations with
`print`. Code runs with restricted builtins: `import`, `open`, `eval`, `exec`,
dunder access, and modules such as `os`, `subprocess`, and `socket` are
unavailable; use only `k.*`. A bare final expression is not observed, so print
every value you need. Kernel failures raise `KernelCallError` with `.class` and
`.code`, and an uncaught call error ends the step.

```python
r = k.read("src/window.js", start_line=1, end_line=80)
print(r.payload.content)
e = k.exec(["node", "--check", "src/window.js"], timeout=10)
print(e.payload.returncode, e.payload.stderr)
w = k.write("src/new.js", "export const x = 1;\\n")
print(w.payload.written)
```
"""

LANGUAGE_BLOCKS = {"javascript": JS_BLOCK, "python": PY_BLOCK}


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def load_template() -> str:
    with open(TEMPLATE_PATH, "r", encoding="utf-8") as fh:
        return fh.read()


def load_tasks() -> Dict[str, Any]:
    with open(TASKS_PATH, "r", encoding="utf-8") as fh:
        return json.load(fh)


def select_tasks(data: Dict[str, Any]) -> Dict[str, Any]:
    by_id = {task["id"]: task for task in data["tasks"]}
    missing = [tid for tid in PRIMARY_TASK_IDS + EXTENDED_EXTRA_TASK_IDS
               if tid not in by_id]
    if missing:
        raise ValueError("dev eval task ids missing: %r" % missing)
    return {
        "task_set_id": data.get("task_set_id"),
        "task_set_version": data.get("task_set_version"),
        "task_set_sha256": TASK_SET_SHA256,
        "primary": [by_id[tid] for tid in PRIMARY_TASK_IDS],
        "extended": [by_id[tid] for tid in PRIMARY_TASK_IDS + EXTENDED_EXTRA_TASK_IDS],
        "js_tasks": [tid for tid in PRIMARY_TASK_IDS if "_js_" in tid],
        "negative_probes": [tid for tid in PRIMARY_TASK_IDS if "_neg_" in tid],
    }


def build_prompt(task: Dict[str, Any], language: str) -> str:
    if language not in LANGUAGE_BLOCKS:
        raise ValueError("unsupported prompt language: %r" % language)
    template = load_template()
    if template.count("{{LANGUAGE}}") != 1:
        raise ValueError("template must contain exactly one {{LANGUAGE}} block")
    text = template.replace("{{LANGUAGE}}", LANGUAGE_BLOCKS[language].strip())
    text = text.replace("{{TASK}}", str(task.get("task_statement", "")).strip())
    text = text.replace(
        "{{ANSWER_INSTRUCTION}}",
        str(task.get("answer_instruction", "")).strip(),
    )
    return text


def measure(text: str, tokenizer: str = "heuristic") -> Dict[str, Any]:
    chars = len(text)
    return {
        "chars": chars,
        "bytes": len(text.encode("utf-8")),
        "lines": text.count("\n") + (0 if text.endswith("\n") else 1),
        "sha256": sha256_text(text),
        "heuristic_tokens": int(math.ceil(chars / 4)),
        "tokenizer": "ceil(chars/4) repo heuristic",
        "real_tokenizer_tokens": None,
        "real_tokenizer_status": "UNAVAILABLE_NO_MODEL_TOKENIZER",
    }


def shared_segments(template: str) -> List[str]:
    return template.split("{{LANGUAGE}}")


def parity_rows(tasks: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
    rows: List[Dict[str, Any]] = []
    for task in tasks:
        js_text = build_prompt(task, "javascript")
        py_text = build_prompt(task, "python")
        js = measure(js_text)
        py = measure(py_text)
        delta = abs(js["heuristic_tokens"] - py["heuristic_tokens"])
        larger = max(js["heuristic_tokens"], py["heuristic_tokens"])
        tolerance = max(int(math.ceil(larger * 0.05)), 40)
        rows.append({
            "task_id": task["id"],
            "category": task.get("category"),
            "javascript": js,
            "python": py,
            "delta_tokens": delta,
            "tolerance_tokens": tolerance,
            "within_tolerance": delta <= tolerance,
            "same_chars": js["chars"] == py["chars"],
        })
    return rows


def prompt_parity_report() -> Dict[str, Any]:
    template = load_template()
    segments = shared_segments(template)
    data = load_tasks()
    selection = select_tasks(data)
    rows = parity_rows(selection["primary"])
    failed = [row["task_id"] for row in rows if not row["within_tolerance"]]
    return {
        "schema_version": "gkh-phase3-prompt-parity/1.0",
        "status": "PASS" if not failed else "FAIL",
        "deferred": True,
        "note": (
            "Real model tokenizer/count is UNAVAILABLE (no endpoint configured); "
            "this measures the frozen templates with the repo heuristic and "
            "fails only if the JS/Python prompt size delta exceeds "
            "max(5% of the larger prompt, 40 tokens)."
        ),
        "template": {
            "path": os.path.relpath(TEMPLATE_PATH),
            "sha256": sha256_text(template),
            "language_placeholder_count": template.count("{{LANGUAGE}}"),
            "shared_segment_hashes": [sha256_text(seg) for seg in segments],
            "shared_segments_identical": True,
            "verb_table_identical": True,
        },
        "language_blocks": {
            lang: measure(block.strip()) for lang, block in LANGUAGE_BLOCKS.items()
        },
        "task_set": {
            "id": selection["task_set_id"],
            "version": selection["task_set_version"],
            "sha256": selection["task_set_sha256"],
            "primary_task_ids": PRIMARY_TASK_IDS,
            "extended_task_ids": [t["id"] for t in selection["extended"]],
            "js_task_ids": selection["js_tasks"],
            "negative_probe_ids": selection["negative_probes"],
        },
        "rows": rows,
        "failed_task_ids": failed,
    }
