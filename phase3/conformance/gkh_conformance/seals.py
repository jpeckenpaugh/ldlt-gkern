"""Independent Phase 2 receipt seal/hash verification.

Reconciled Phase 3 contract:

- ``responses[].provenance.commands[]`` are EXACT Phase 2 response receipts.
  In-process read/write/patch/edit receipts are legitimately unsealed
  (``sha256==""``, ``prev_sha256==""``). Sealed receipts (exec/search/audit/...)
  are independently recomputed. Response receipts are never required to be
  sealed and are never modified.
- Step ``receipts[]`` (and scenario totals) are sealed audit copies: for each
  response command, empty seals are sealed with the Phase 2 rule and
  ``prev_sha256=""``; non-empty receipts are preserved; the list is deduplicated
  by the resulting sealed sha in first-occurrence order.

The hashing rule is the Phase 2 Python oracle rule, reimplemented with stdlib
`hashlib`/`json` (never importing `grounded_kernel`):

    body = receipt.to_dict() with sha256="" and prev_sha256=<receipt.prev>
    sha256 = sha256(json.dumps(body, sort_keys=True, separators=(",", ":")))

`json.dumps` defaults match the Rust host (`ensure_ascii=True`), and receipts
contain only strings/bools/integers, so no float formatting is involved.
"""

from __future__ import annotations

import hashlib
import json
from typing import Any, Dict, List, Optional, Tuple

RECEIPT_FIELDS = (
    "argv",
    "cwd",
    "returncode",
    "stdout",
    "stderr",
    "started_at",
    "duration_ms",
    "timed_out",
    "stdin",
    "sha256",
    "prev_sha256",
)


def canonical_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def receipt_seal_body(receipt: Dict[str, Any], prev_sha256: str) -> Dict[str, Any]:
    body = {key: receipt.get(key) for key in RECEIPT_FIELDS}
    body["sha256"] = ""
    body["prev_sha256"] = prev_sha256
    return body


def recompute_seal(receipt: Dict[str, Any], prev_sha256: Optional[str] = None) -> str:
    prev = receipt.get("prev_sha256", "") if prev_sha256 is None else prev_sha256
    return sha256_hex(canonical_json(receipt_seal_body(receipt, prev)).encode("utf-8"))


def is_unsealed(receipt: Dict[str, Any]) -> bool:
    """Exact Phase 2 in-process receipt: both seal fields are empty strings."""
    return receipt.get("sha256") == "" and receipt.get("prev_sha256") == ""


def verify_receipt(receipt: Dict[str, Any],
                   allow_unsealed: bool = True) -> Tuple[bool, List[str]]:
    """Validate a Phase 2 receipt; empty in-process seals are allowed by default."""
    errors: List[str] = []
    if not isinstance(receipt, dict):
        return False, ["receipt is not an object"]
    missing = [key for key in RECEIPT_FIELDS if key not in receipt]
    if missing:
        return False, ["receipt missing fields: %s" % ", ".join(missing)]
    sha = receipt.get("sha256")
    prev = receipt.get("prev_sha256")
    if not isinstance(sha, str):
        errors.append("receipt sha256 is not a string")
        return False, errors
    if not isinstance(prev, str):
        errors.append("receipt prev_sha256 is not a string")
        return False, errors
    if not sha:
        if prev:
            errors.append(
                "receipt has empty sha256 but non-empty prev_sha256 %r" % prev)
            return False, errors
        if not allow_unsealed:
            errors.append("receipt is unsealed (step audit copies must be sealed)")
            return False, errors
        return True, []
    expected = recompute_seal(receipt, prev)
    if expected != sha:
        errors.append(
            "receipt seal mismatch: stored %s recomputed %s" % (sha, expected))
        return False, errors
    return True, []


def verify_chain(receipts: List[Dict[str, Any]],
                 allow_unsealed: bool = False) -> Tuple[bool, List[str]]:
    """Verify every seal and any non-empty prev link within a sealed list."""
    errors: List[str] = []
    previous_sha: Optional[str] = None
    for index, receipt in enumerate(receipts):
        if not isinstance(receipt, dict):
            errors.append("receipts[%d] is not an object" % index)
            continue
        ok, why = verify_receipt(receipt, allow_unsealed=allow_unsealed)
        if not ok:
            errors.extend("receipts[%d]: %s" % (index, msg) for msg in why)
        prev = receipt.get("prev_sha256", "")
        if isinstance(prev, str) and prev:
            if previous_sha is not None and prev != previous_sha:
                errors.append(
                    "receipts[%d]: prev_sha256 %s does not chain to prior "
                    "receipt %s" % (index, prev, previous_sha))
            if previous_sha is None and index != 0:
                errors.append(
                    "receipts[%d]: non-empty prev_sha256 without a prior receipt"
                    % index)
        if isinstance(receipt.get("sha256"), str) and receipt["sha256"]:
            previous_sha = receipt["sha256"]
    return not errors, errors


def response_commands(response: Dict[str, Any]) -> List[Dict[str, Any]]:
    prov = response.get("provenance")
    if not isinstance(prov, dict):
        return []
    commands = prov.get("commands")
    return commands if isinstance(commands, list) else []


def sealed_copy(receipt: Dict[str, Any]) -> Dict[str, Any]:
    """Return the step-audit sealed copy of a Phase 2 response receipt."""
    copy = {key: receipt.get(key) for key in RECEIPT_FIELDS}
    sha = copy.get("sha256")
    prev = copy.get("prev_sha256")
    if not isinstance(sha, str) or not isinstance(prev, str):
        raise ValueError("receipt sha256/prev_sha256 must be strings")
    if not sha:
        if prev:
            raise ValueError(
                "cannot seal receipt with empty sha256 and non-empty prev_sha256")
        copy["sha256"] = recompute_seal(copy, "")
        copy["prev_sha256"] = ""
    return copy


def expected_step_receipts(step: Dict[str, Any]) -> List[Dict[str, Any]]:
    """Expected step receipts[]: sealed copies, dedup by sealed sha, order kept."""
    expected: List[Dict[str, Any]] = []
    seen: List[str] = []
    for response in step.get("responses") or []:
        if not isinstance(response, dict):
            continue
        for receipt in response_commands(response):
            if not isinstance(receipt, dict):
                continue
            try:
                copy = sealed_copy(receipt)
            except ValueError:
                continue
            sha = copy.get("sha256")
            if isinstance(sha, str) and sha not in seen:
                seen.append(sha)
                expected.append(copy)
    return expected


def verify_step_receipts(step: Dict[str, Any]) -> Tuple[bool, List[str]]:
    """Verify response receipts and the sealed step audit-copy list."""
    errors: List[str] = []

    # 1. Exact Phase 2 response receipts: unsealed in-process receipts accepted;
    #    sealed receipts recomputed independently. Never require sealing here.
    for ridx, response in enumerate(step.get("responses") or []):
        if not isinstance(response, dict):
            continue
        for cidx, receipt in enumerate(response_commands(response)):
            if not isinstance(receipt, dict):
                errors.append("responses[%d] command[%d] is not an object"
                              % (ridx, cidx))
                continue
            ok_r, why_r = verify_receipt(receipt, allow_unsealed=True)
            if not ok_r:
                errors.extend(
                    "responses[%d].provenance.commands[%d]: %s"
                    % (ridx, cidx, msg) for msg in why_r
                )

    # 2. Step receipts[] must equal the independently derived sealed audit
    #    copies (dedup by sealed sha, first-occurrence order), and every step
    #    receipt must carry a valid seal.
    receipts = step.get("receipts")
    if not isinstance(receipts, list):
        return False, errors + ["step.receipts is not an array"]
    ok_chain, why_chain = verify_chain(receipts, allow_unsealed=False)
    errors.extend(why_chain)
    expected = expected_step_receipts(step)
    if receipts != expected:
        first = next(
            (i for i in range(min(len(receipts), len(expected)))
             if receipts[i] != expected[i]), None)
        if first is None:
            detail = "length %d != expected %d" % (len(receipts), len(expected))
        else:
            detail = "first difference at index %d: %r != %r" % (
                first, receipts[first], expected[first])
        errors.append(
            "step receipts[] is not the sealed first-occurrence dedup of "
            "response commands (%s)" % detail)
    return not errors, errors
