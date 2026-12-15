"""Generic result/snapshot/receipt validation for conformance runs."""

from __future__ import annotations

import hashlib
import json
from typing import Any, Dict, List

from . import seals


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def verify_snapshot(snapshot: Any) -> List[str]:
    errors: List[str] = []
    if not isinstance(snapshot, dict):
        return ["snapshot is not an object"]
    files = snapshot.get("workspace_files")
    if not isinstance(files, dict):
        return ["snapshot.workspace_files is not an object"]
    keys = list(files.keys())
    if keys != sorted(keys):
        errors.append("snapshot.workspace_files is not sorted by relative path")
    for path, entry in files.items():
        if not isinstance(entry, dict):
            errors.append("snapshot %r is not an object" % path)
            continue
        encoding = entry.get("encoding")
        size = entry.get("size")
        digest = entry.get("sha256")
        text = entry.get("text")
        if encoding == "utf8":
            if not isinstance(text, str):
                errors.append("snapshot %r utf8 text must be a string" % path)
                continue
            data = text.encode("utf-8")
        elif encoding == "base64":
            if text is not None:
                errors.append("snapshot %r base64 text must be null" % path)
            data = b""
        else:
            errors.append("snapshot %r has invalid encoding %r" % (path, encoding))
            continue
        if isinstance(size, int) and size != len(data) and encoding == "utf8":
            errors.append("snapshot %r size %r != %d" % (path, size, len(data)))
        if isinstance(digest, str) and digest != _sha(data):
            errors.append("snapshot %r sha256 mismatch" % path)
    return errors


def verify_execute_step(step: Dict[str, Any]) -> List[str]:
    errors: List[str] = []
    responses = step.get("responses")
    host_errors = step.get("host_errors")
    if not isinstance(responses, list):
        errors.append("responses is not an array")
        responses = []
    if not isinstance(host_errors, list):
        errors.append("host_errors is not an array")
        host_errors = []
    call_count = step.get("call_count")
    if call_count != len(responses) + len(host_errors):
        errors.append(
            "call_count %r != responses(%d)+host_errors(%d)"
            % (call_count, len(responses), len(host_errors))
        )

    observation = 0
    for idx, response in enumerate(responses):
        if not isinstance(response, dict):
            errors.append("responses[%d] is not an object" % idx)
            continue
        payload = response.get("payload")
        if not isinstance(payload, dict):
            errors.append("responses[%d].payload is not an object" % idx)
            continue
        expected = len(json.dumps(payload, ensure_ascii=True)) // 4
        if response.get("token_estimate") != expected:
            errors.append(
                "responses[%d].token_estimate %r != independent %d"
                % (idx, response.get("token_estimate"), expected)
            )
        observation += expected
    if step.get("observation_token_estimate") != observation:
        errors.append(
            "observation_token_estimate %r != sum of responses (%d)"
            % (step.get("observation_token_estimate"), observation)
        )

    # Response receipts stay exact Phase 2 (unsealed in-process receipts are
    # valid); step receipts[] must equal the sealed audit copies.
    ok, why = seals.verify_step_receipts(step)
    errors.extend(why)

    console = step.get("console")
    if isinstance(console, list):
        stdout = "".join(e.get("text", "") for e in console
                         if isinstance(e, dict) and e.get("stream") == "stdout")
        stderr = "".join(e.get("text", "") for e in console
                         if isinstance(e, dict) and e.get("stream") == "stderr")
        if stdout != step.get("stdout"):
            errors.append("step.stdout is not concat of stdout console events")
        if stderr != step.get("stderr"):
            errors.append("step.stderr is not concat of stderr console events")
    else:
        errors.append("console is not an array")
    output_bytes = len(str(step.get("stdout", "")).encode("utf-8")) + \
        len(str(step.get("stderr", "")).encode("utf-8"))
    if step.get("output_bytes") != output_bytes:
        errors.append(
            "output_bytes %r != UTF-8 bytes of stdout+stderr (%d)"
            % (step.get("output_bytes"), output_bytes)
        )
    return errors


def verify_result(result: Dict[str, Any]) -> List[str]:
    errors: List[str] = []
    totals = result.get("totals") or {}
    steps = result.get("steps") or []
    k_calls = 0
    receipts = 0
    observation = 0
    output_bytes = 0
    any_timeout = False
    any_error = False
    for idx, step in enumerate(steps):
        if not isinstance(step, dict):
            errors.append("steps[%d] is not an object" % idx)
            continue
        if step.get("kind") == "execute":
            errors.extend("steps[%d]: %s" % (idx, e)
                          for e in verify_execute_step(step))
            k_calls += step.get("call_count", 0) if isinstance(
                step.get("call_count"), int) else 0
            receipts += len(step.get("receipts") or [])
            observation += step.get("observation_token_estimate", 0) if isinstance(
                step.get("observation_token_estimate"), int) else 0
            output_bytes += step.get("output_bytes", 0) if isinstance(
                step.get("output_bytes"), int) else 0
            if step.get("status") == "timeout":
                any_timeout = True
            elif step.get("status") == "error":
                any_error = True
    if totals.get("k_calls") != k_calls:
        errors.append("totals.k_calls %r != %d" % (totals.get("k_calls"), k_calls))
    if totals.get("receipt_count") != len(
            {r.get("sha256") for step in steps
             if isinstance(step, dict) and step.get("kind") == "execute"
             for r in (step.get("receipts") or []) if isinstance(r, dict)}):
        errors.append("totals.receipt_count is not the deduplicated receipt count")
    if totals.get("observation_token_estimate") != observation:
        errors.append("totals.observation_token_estimate mismatch")
    if totals.get("output_bytes") != output_bytes:
        errors.append("totals.output_bytes mismatch")
    expected_status = "timeout" if any_timeout else ("error" if any_error else "ok")
    if result.get("status") != expected_status:
        errors.append("top-level status %r != %r"
                      % (result.get("status"), expected_status))
    errors.extend(verify_snapshot(result.get("snapshot")))
    return errors
