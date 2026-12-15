"""Deterministic normalization for Phase 3 conformance comparisons.

Raw host results contain real temp roots, wall-clock timestamps, durations and
receipt seals. Seals are validated *before* normalization (see seals.py); this
module only rewrites the contract-volatile fields named in
`CODE_MODE_CONTRACT.md` §9:

- scenario temp root / resolved temp root -> ``<TMP>``
- ISO-8601 timestamps (started_at, provenance.timestamp) -> ``<TIMESTAMP>``
- duration_ms values -> ``<DURATION>`` (timing assertions use the raw value)
- validated receipt sha256/prev_sha256 -> ``<SHA256>``

Everything else (payload keys/order/content, receipt argv/cwd/returncode/
stdout/stderr/timed_out/stdin) is preserved so kernel parity drift is caught.
"""

from __future__ import annotations

import os
import re
from typing import Any, Dict, Iterable, List, Set

ISO_RE = re.compile(
    r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})"
)
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
TIMESTAMP_KEYS = {"started_at", "timestamp", "created_at"}


def _collect_strings(value: Any, out: List[str]) -> None:
    if isinstance(value, str):
        out.append(value)
    elif isinstance(value, list):
        for item in value:
            _collect_strings(item, out)
    elif isinstance(value, dict):
        for item in value.values():
            _collect_strings(item, out)


def infer_temp_roots(result: Dict[str, Any]) -> List[str]:
    """Infer the scenario temp root(s) from workspace-scoped paths.

    The host fixture layout is ``<TMP>/<workspace_name>`` (workspace) with
    ``<TMP>/{home,tmp,bin}`` siblings. Receipt cwd and status payload cwd carry
    the workspace path; deriving the parent never guesses unrelated paths.
    """
    workspace = ""
    session = result.get("session")
    if isinstance(session, dict):
        workspace = str(session.get("workspace_name") or "")
    candidates: Set[str] = set()
    strings: List[str] = []
    _collect_strings(result, strings)
    for text in strings:
        if not text or not os.path.isabs(text):
            continue
        if workspace and text.rstrip("/").endswith("/" + workspace):
            candidates.add(os.path.dirname(text.rstrip("/")))
        # Normalize receipts may already carry a resolved path under /private.
        for marker in ("/home", "/tmp", "/bin"):
            if text.endswith(marker) and len(text) > len(marker):
                candidates.add(text[: -len(marker)])
    roots: List[str] = []
    for root in sorted(candidates, key=len, reverse=True):
        variants = {root}
        try:
            variants.add(os.path.realpath(root))
        except OSError:
            pass
        for variant in variants:
            if variant and variant not in roots:
                roots.append(variant)
    # Longest first so nested variants are replaced before their parents.
    return sorted(roots, key=len, reverse=True)


def normalize_string(value: str, temp_roots: Iterable[str]) -> str:
    for root in temp_roots:
        value = value.replace(root, "<TMP>")
    return ISO_RE.sub("<TIMESTAMP>", value)


def normalize_value(value: Any, temp_roots: Iterable[str],
                    normalize_duration: bool = True,
                    parent_key: str = "") -> Any:
    if isinstance(value, str):
        return normalize_string(value, temp_roots)
    if isinstance(value, list):
        return [normalize_value(item, temp_roots, normalize_duration, parent_key)
                for item in value]
    if isinstance(value, dict):
        out: Dict[str, Any] = {}
        for key, child in value.items():
            if key in ("sha256", "prev_sha256") and isinstance(child, str):
                out[key] = "<SHA256>" if child else ""
                continue
            if key in TIMESTAMP_KEYS and isinstance(child, str):
                out[key] = "<TIMESTAMP>"
                continue
            if key == "duration_ms" and normalize_duration:
                out[key] = "<DURATION>"
                continue
            out[key] = normalize_value(child, temp_roots, normalize_duration, key)
        return out
    return value


def parity_view(result: Dict[str, Any]) -> Dict[str, Any]:
    """Language-neutral view used for paired JS/Python parity cases.

    Exact console text, runtime identity, source text and language tag are
    excluded: CASES.md allows those to differ unless a case pins them. Payloads,
    response metadata, receipts, host_errors, counts and snapshots are kept.
    """
    roots = infer_temp_roots(result)

    def clean_response(response: Dict[str, Any]) -> Dict[str, Any]:
        payload = response.get("payload")
        ok = not (isinstance(payload, dict) and bool(payload.get("error")))
        return {
            "verb": response.get("verb"),
            "ok": ok,
            "payload": normalize_value(payload, roots),
            "token_estimate": response.get("token_estimate"),
            "estimate_method": response.get("estimate_method"),
            "budget": response.get("budget"),
            "truncated": response.get("truncated"),
            "provenance": normalize_value(response.get("provenance"), roots),
        }

    steps: List[Dict[str, Any]] = []
    for step in result.get("steps") or []:
        if not isinstance(step, dict) or step.get("kind") != "execute":
            continue
        steps.append(
            {
                "status": step.get("status"),
                "error": normalize_value(step.get("error"), roots),
                "timed_out": step.get("timed_out"),
                "killed": step.get("killed"),
                "console": None,
                "stdout": None,
                "stderr": None,
                "output_bytes": None,
                "output_truncated": None,
                "call_count": step.get("call_count"),
                "responses": [clean_response(r) for r in step.get("responses") or []],
                "receipts": normalize_value(step.get("receipts") or [], roots),
                "host_errors": normalize_value(step.get("host_errors") or [], roots),
                "observation_token_estimate": step.get("observation_token_estimate"),
            }
        )
    totals = result.get("totals") or {}
    return {
        "status": result.get("status"),
        "steps": steps,
        "totals": {
            "k_calls": totals.get("k_calls"),
            "receipt_count": totals.get("receipt_count"),
            "observation_token_estimate": totals.get("observation_token_estimate"),
        },
        "snapshot": normalize_value(result.get("snapshot"), roots),
    }
