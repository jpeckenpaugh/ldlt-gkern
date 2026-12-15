"""Independent receipt seal validation, normalization and comparison for Phase 2.

Stdlib-only (Python 3.9+). MUST NOT import `grounded_kernel`; canonical JSON
and SHA-256 seal recomputation are implemented independently per
`phase2/PARITY_CONTRACT.md` §2.1 and §8.
"""

from __future__ import annotations

import copy
import hashlib
import json
import os
import re
from typing import Any, Dict, Iterable, Iterator, List, Optional, Tuple


# ---------------------------------------------------------------------------
# Canonical JSON / seal hashing (independent implementation)
# ---------------------------------------------------------------------------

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
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def default_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=True, default=str)


def sha256_hex(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def receipt_body(receipt: Dict[str, Any]) -> Dict[str, Any]:
    """The 11-field receipt body used by CommandReceipt.seal (sha256 blank)."""
    body = {
        "argv": list(receipt.get("argv", [])),
        "cwd": receipt.get("cwd", ""),
        "returncode": receipt.get("returncode", 0),
        "stdout": receipt.get("stdout", ""),
        "stderr": receipt.get("stderr", ""),
        "started_at": receipt.get("started_at", ""),
        "duration_ms": receipt.get("duration_ms", 0),
        "timed_out": receipt.get("timed_out", False),
        "stdin": receipt.get("stdin", ""),
        "sha256": "",
        "prev_sha256": receipt.get("prev_sha256", ""),
    }
    return body


def recompute_receipt_seal(receipt: Dict[str, Any]) -> str:
    return sha256_hex(canonical_json(receipt_body(receipt)))


def compute_entry_hash(entry: Dict[str, Any]) -> str:
    body = {
        k: v
        for k, v in entry.items()
        if k not in ("entry_hash", "payload_full", "receipts")
    }
    return sha256_hex(canonical_json(body))


def hash_receipt(receipt: Dict[str, Any]) -> str:
    """Independent mirror of ledger._hash_receipt for dict inputs."""
    if isinstance(receipt, dict) and receipt.get("sha256"):
        return str(receipt["sha256"])
    return sha256_hex(canonical_json(receipt))


# ---------------------------------------------------------------------------
# §8.1 per-side receipt seal validation
# ---------------------------------------------------------------------------

def _invalid(entry: dict, op_index: Optional[int], op: Optional[dict], location: str, reason: str) -> dict:
    return {
        "op_index": op_index,
        "op_id": op.get("id") if isinstance(op, dict) else None,
        "op": op.get("op") if isinstance(op, dict) else None,
        "location": location,
        "reason": reason,
        **(entry or {}),
    }


def _check_receipt(
    receipt: Any,
    invalid: List[dict],
    op_index: int,
    op: dict,
    location: str,
    counters: Dict[str, int],
    *,
    require_sealed: bool = False,
) -> Optional[str]:
    """Validate one receipt dict. Returns recomputed hash if nonempty sha."""
    if not isinstance(receipt, dict):
        invalid.append(_invalid({}, op_index, op, location, "receipt is not an object"))
        return None
    missing = [f for f in RECEIPT_FIELDS if f not in receipt]
    if missing:
        invalid.append(
            _invalid({}, op_index, op, location, f"receipt missing fields: {missing}")
        )
        return None
    counters["total_receipts"] += 1
    sha = receipt.get("sha256", "")
    prev = receipt.get("prev_sha256", "")
    if not isinstance(sha, str) or not isinstance(prev, str):
        invalid.append(_invalid({}, op_index, op, location, "sha256/prev_sha256 not strings"))
        return None
    if require_sealed and not sha:
        invalid.append(_invalid({}, op_index, op, location, "sealed receipt has empty sha256"))
        return None
    if not sha:
        if prev != "":
            invalid.append(
                _invalid({}, op_index, op, location, "empty sha256 receipt has non-empty prev_sha256")
            )
        return None
    counters["checked_hashes"] += 1
    recomputed = recompute_receipt_seal(receipt)
    if recomputed != sha:
        invalid.append(
            _invalid(
                {"expected": recomputed, "got": sha},
                op_index,
                op,
                location,
                "receipt sha256 does not match canonical seal recomputation",
            )
        )
    return recomputed


def validate_seals(raw_result: Any, scenario: Optional[dict] = None) -> dict:
    """Validate all receipt seal contexts in a raw result per PARITY_CONTRACT §8.1.

    Returns {"checked_hashes": int, "invalid": [...]}. `checked_hashes` counts
    non-empty receipt sha256 values independently recomputed; `invalid` lists
    all failures (including empty-sha prev_sha256 violations, receipt_seal
    consistency failures and receipt_hash_validity mismatches).
    """
    invalid: List[dict] = []
    counters = {"checked_hashes": 0, "total_receipts": 0}
    if not isinstance(raw_result, dict):
        return {"checked_hashes": 0, "invalid": [_invalid({}, None, None, "$", "result is not an object")]}

    ops = raw_result.get("operations")
    if not isinstance(ops, list):
        return {"checked_hashes": 0, "invalid": [_invalid({}, None, None, "$.operations", "operations is not a list")]}

    scenario_ops: Optional[List[dict]] = None
    if isinstance(scenario, dict) and isinstance(scenario.get("operations"), list):
        scenario_ops = scenario["operations"]

    for i, op in enumerate(ops):
        if not isinstance(op, dict):
            invalid.append(_invalid({}, i, None, f"$.operations[{i}]", "operation result is not an object"))
            continue
        status = op.get("status")
        if status != "ok":
            continue

        # (a) response provenance receipts
        if "response" in op:
            resp = op.get("response")
            if not isinstance(resp, dict):
                invalid.append(_invalid({}, i, op, f"$.operations[{i}].response", "response is not an object"))
            else:
                prov = resp.get("provenance")
                cmds = prov.get("commands") if isinstance(prov, dict) else None
                if not isinstance(cmds, list):
                    invalid.append(
                        _invalid({}, i, op, f"$.operations[{i}].response.provenance.commands", "commands is not a list")
                    )
                else:
                    expected_validity: List[Optional[bool]] = []
                    for j, receipt in enumerate(cmds):
                        loc = f"$.operations[{i}].response.provenance.commands[{j}]"
                        recomputed = _check_receipt(receipt, invalid, i, op, loc, counters)
                        if isinstance(receipt, dict):
                            if not receipt.get("sha256"):
                                expected_validity.append(None)
                            else:
                                expected_validity.append(
                                    recomputed == receipt.get("sha256")
                                )
                        else:
                            expected_validity.append(None)
                    rhv = op.get("receipt_hash_validity")
                    if rhv != expected_validity:
                        invalid.append(
                            _invalid(
                                {"expected": expected_validity, "got": rhv},
                                i,
                                op,
                                f"$.operations[{i}].receipt_hash_validity",
                                "receipt_hash_validity does not match recomputed seals",
                            )
                        )

        # (b) receipt_run value.receipt
        if op.get("op") == "receipt_run":
            value = op.get("value")
            receipt = value.get("receipt") if isinstance(value, dict) else None
            loc = f"$.operations[{i}].value.receipt"
            recomputed = _check_receipt(receipt, invalid, i, op, loc, counters)
            if isinstance(value, dict) and isinstance(receipt, dict):
                sha = receipt.get("sha256", "")
                exp_sealed = bool(sha)
                exp_valid = bool(sha) and recomputed == sha
                if value.get("hash_sealed") is not exp_sealed:
                    invalid.append(
                        _invalid(
                            {"expected": exp_sealed, "got": value.get("hash_sealed")},
                            i,
                            op,
                            f"$.operations[{i}].value.hash_sealed",
                            "hash_sealed mismatch",
                        )
                    )
                if value.get("hash_valid") is not exp_valid:
                    invalid.append(
                        _invalid(
                            {"expected": exp_valid, "got": value.get("hash_valid")},
                            i,
                            op,
                            f"$.operations[{i}].value.hash_valid",
                            "hash_valid mismatch",
                        )
                    )

        # (c) receipt_seal value.sealed
        if op.get("op") == "receipt_seal":
            value = op.get("value")
            sealed = value.get("sealed") if isinstance(value, dict) else None
            loc = f"$.operations[{i}].value.sealed"
            recomputed = _check_receipt(
                sealed, invalid, i, op, loc, counters, require_sealed=True
            )
            if isinstance(sealed, dict) and recomputed is not None:
                exp_valid = recomputed == sealed.get("sha256")
                if value.get("hash_valid") is not exp_valid:
                    invalid.append(
                        _invalid(
                            {"expected": exp_valid, "got": value.get("hash_valid")},
                            i,
                            op,
                            f"$.operations[{i}].value.hash_valid",
                            "receipt_seal hash_valid does not match recomputation",
                        )
                    )
                if scenario_ops is not None and i < len(scenario_ops):
                    args = scenario_ops[i].get("args") if isinstance(scenario_ops[i], dict) else None
                    if isinstance(args, dict):
                        expected_prev = args.get("prev_sha256", "")
                        if sealed.get("prev_sha256") != expected_prev:
                            invalid.append(
                                _invalid(
                                    {"expected": expected_prev, "got": sealed.get("prev_sha256")},
                                    i,
                                    op,
                                    loc + ".prev_sha256",
                                    "sealed prev_sha256 does not equal receipt_seal arg",
                                )
                            )

    return {"checked_hashes": counters["checked_hashes"], "invalid": invalid}


# ---------------------------------------------------------------------------
# §8.1 per-side ledger diagnostics (reported; not itself a hard failure)
# ---------------------------------------------------------------------------

def ledger_diagnostics(raw_result: Any) -> dict:
    journals: Dict[str, Any] = {}
    if not isinstance(raw_result, dict):
        return {"journals": journals, "all_chain_ok": True}
    snapshot = raw_result.get("snapshot")
    artifacts = snapshot.get("ledger_artifacts") if isinstance(snapshot, dict) else None
    session = raw_result.get("session")
    workspace = session.get("cwd") if isinstance(session, dict) else ""
    if not isinstance(artifacts, dict):
        return {"journals": journals, "all_chain_ok": True}

    for key in sorted(artifacts.keys()):
        if not isinstance(key, str) or not key.endswith(".jsonl"):
            continue
        lines = artifacts.get(key)
        if not isinstance(lines, list):
            journals[key] = {
                "entries": 0,
                "sequence_ok": False,
                "linkage_ok": False,
                "hash_ok": False,
                "digest_ok": None,
                "digest_checked": 0,
                "chain_ok": False,
            }
            continue
        sequence_ok = True
        linkage_ok = True
        hash_ok = True
        digest_ok: Optional[bool] = None
        digest_checked = 0
        expected_prev = "0" * 64
        expected_seq = 0
        for entry in lines:
            if not isinstance(entry, dict) or "__unparseable__" in entry:
                sequence_ok = linkage_ok = hash_ok = False
                expected_seq += 1
                expected_prev = None
                continue
            if entry.get("sequence") != expected_seq:
                sequence_ok = False
            if entry.get("prev_hash") != expected_prev:
                linkage_ok = False
            try:
                computed = compute_entry_hash(entry)
            except Exception:
                computed = None
            stored_hash = entry.get("entry_hash")
            if not isinstance(stored_hash, str) or stored_hash != computed:
                hash_ok = False
            expected_prev = stored_hash if isinstance(stored_hash, str) else None
            expected_seq += 1

            payload = entry.get("payload")
            if isinstance(payload, dict) and (
                "_digest" in payload or "_bytes" in payload or "_journal" in payload
            ):
                digest_checked += 1
                if digest_ok is None:
                    digest_ok = True
                if "payload_full" not in entry:
                    digest_ok = False
                else:
                    payload_str = default_json(entry.get("payload_full"))
                    expected_digest = sha256_hex(payload_str)
                    expected_journal = str(
                        os.path.join(
                            workspace,
                            ".gkh",
                            "ledger",
                            f"{entry.get('session_id', '')}.jsonl",
                        )
                    )
                    if (
                        payload.get("_digest") != expected_digest
                        or payload.get("_bytes") != len(payload_str)
                        or payload.get("_journal") != expected_journal
                    ):
                        digest_ok = False
        chain_ok = sequence_ok and linkage_ok and hash_ok
        journals[key] = {
            "entries": len(lines),
            "sequence_ok": sequence_ok,
            "linkage_ok": linkage_ok,
            "hash_ok": hash_ok,
            "digest_ok": digest_ok,
            "digest_checked": digest_checked,
            "chain_ok": chain_ok,
        }
    all_ok = all(j["chain_ok"] for j in journals.values())
    return {"journals": journals, "all_chain_ok": all_ok}


# ---------------------------------------------------------------------------
# §8.2 normalization
# ---------------------------------------------------------------------------

OS_ERR_PAREN_RE = re.compile(r"\(\[Errno \d+\] [^)]*\)")
OS_ERROR_TAIL_RE = re.compile(r"\[grounded-kernel\] OS ERROR: .*")
CORRUPT_JOURNAL_RE = re.compile(r"(local journal is corrupt: .*?\.jsonl: ).*$", re.S)
TIMESTAMP_RE = re.compile(
    r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})"
)
CI_LOG_EPOCH_RE = re.compile(r"(ci_[A-Za-z0-9_.-]+?)_\d{10,}\.log")


def _normalize_string(value: str, tmp_candidates: List[str]) -> str:
    s = value
    for candidate in tmp_candidates:
        s = s.replace(candidate, "<TMP>")
    s = OS_ERR_PAREN_RE.sub("(<OS_ERROR>)", s)
    s = OS_ERROR_TAIL_RE.sub("[grounded-kernel] OS ERROR: <OS_ERROR>", s)
    s = CORRUPT_JOURNAL_RE.sub(r"\1<JSON_ERROR>", s)
    s = TIMESTAMP_RE.sub("<TIMESTAMP>", s)
    s = CI_LOG_EPOCH_RE.sub(r"\1_<EPOCH_MS>.log", s)
    return s


def _normalize_tree(node: Any, tmp_candidates: List[str]) -> Any:
    if isinstance(node, str):
        return _normalize_string(node, tmp_candidates)
    if isinstance(node, list):
        return [_normalize_tree(item, tmp_candidates) for item in node]
    if isinstance(node, dict):
        out = {}
        for key, value in node.items():
            nkey = _normalize_string(key, tmp_candidates) if isinstance(key, str) else key
            out[nkey] = _normalize_tree(value, tmp_candidates)
        return out
    return node


def _normalize_receipt(receipt: Any, kind: str) -> None:
    if not isinstance(receipt, dict):
        return
    sha = receipt.get("sha256")
    prev = receipt.get("prev_sha256")
    if isinstance(sha, str) and sha:
        receipt["sha256"] = "<SHA256>"
        receipt["duration_ms"] = "<DURATION>"
        if isinstance(prev, str) and prev:
            receipt["prev_sha256"] = "<SHA256>"
        else:
            receipt["prev_sha256"] = ""
    else:
        if kind == "receipt_run":
            receipt["duration_ms"] = "<DURATION>"


def normalize_result(raw_result: Any, scenario: Optional[dict] = None) -> Any:
    """Normalize a raw result per PARITY_CONTRACT §8.2.

    Input is not mutated; returns a new normalized structure.
    """
    if not isinstance(raw_result, dict):
        return copy.deepcopy(raw_result)

    tmp_candidates: List[str] = []
    session = raw_result.get("session")
    if isinstance(session, dict):
        cwd = session.get("cwd")
        if isinstance(cwd, str) and cwd:
            parent = os.path.dirname(cwd.rstrip("/")) or "/"
            for candidate in (parent, os.path.realpath(parent)):
                if candidate and candidate not in tmp_candidates:
                    tmp_candidates.append(candidate)
    tmp_candidates.sort(key=len, reverse=True)

    # Save raw ledger_append entry hashes for §8.2.8 response_str replacement.
    raw_ops = raw_result.get("operations")
    ledger_entry_hash_by_index: Dict[int, str] = {}
    if isinstance(raw_ops, list):
        for i, oprec in enumerate(raw_ops):
            if (
                isinstance(oprec, dict)
                and oprec.get("op") == "ledger_append"
                and oprec.get("status") == "ok"
            ):
                resp = oprec.get("response")
                if isinstance(resp, dict) and isinstance(resp.get("payload"), dict):
                    eh = resp["payload"].get("entry_hash")
                    if isinstance(eh, str) and eh:
                        ledger_entry_hash_by_index[i] = eh

    result = copy.deepcopy(raw_result)
    ops = result.get("operations")
    if isinstance(ops, list):
        for i, op in enumerate(ops):
            if not isinstance(op, dict) or op.get("status") != "ok":
                continue
            # §8.2.5 receipts
            if isinstance(op.get("response"), dict):
                prov = op["response"].get("provenance")
                if isinstance(prov, dict) and isinstance(prov.get("commands"), list):
                    for receipt in prov["commands"]:
                        _normalize_receipt(receipt, "provenance")
            if op.get("op") == "receipt_run" and isinstance(op.get("value"), dict):
                _normalize_receipt(op["value"].get("receipt"), "receipt_run")
            if op.get("op") == "receipt_seal" and isinstance(op.get("value"), dict):
                _normalize_receipt(op["value"].get("sealed"), "sealed")
                # value.unsealed: keep input duration_ms/hashes (global rules only)
            # §8.2.7 ledger_append response payload entry_hash
            if op.get("op") == "ledger_append" and isinstance(op.get("response"), dict):
                payload = op["response"].get("payload")
                if isinstance(payload, dict) and "entry_hash" in payload:
                    payload["entry_hash"] = "<ENTRY_HASH>"

    # §8.2.6 ledger journal artifacts
    snapshot = result.get("snapshot")
    if isinstance(snapshot, dict) and isinstance(snapshot.get("ledger_artifacts"), dict):
        for key, value in snapshot["ledger_artifacts"].items():
            if isinstance(key, str) and key.endswith(".jsonl") and isinstance(value, list):
                for entry in value:
                    if isinstance(entry, dict):
                        if "entry_hash" in entry:
                            entry["entry_hash"] = "<ENTRY_HASH>"
                        if "prev_hash" in entry:
                            entry["prev_hash"] = "<ENTRY_HASH>"

    # Global rules 1-4 recursively over strings and keys (preserve order)
    result = _normalize_tree(result, tmp_candidates)

    # §8.2.8 ledger_append response_str raw entry_hash placeholder
    ops_norm = result.get("operations")
    if isinstance(ops_norm, list):
        for i, raw_eh in ledger_entry_hash_by_index.items():
            if i >= len(ops_norm):
                continue
            op = ops_norm[i]
            if isinstance(op, dict) and isinstance(op.get("response_str"), str):
                op["response_str"] = op["response_str"].replace(
                    raw_eh, "<ENTRY_HASH>"
                )
    return result


# ---------------------------------------------------------------------------
# Deep comparison and mismatch diagnostics
# ---------------------------------------------------------------------------

def _json_type(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return type(value).__name__


def values_equal(a: Any, b: Any) -> bool:
    """Recursively compare with JSON type strictness (bool != int, 1 != 1.0)."""
    ta, tb = _json_type(a), _json_type(b)
    if ta != tb:
        return False
    if isinstance(a, dict):
        if len(a) != len(b) or set(a.keys()) != set(b.keys()):
            return False
        return all(values_equal(a[k], b[k]) for k in a)
    if isinstance(a, list):
        if len(a) != len(b):
            return False
        return all(values_equal(x, y) for x, y in zip(a, b))
    if isinstance(a, float):
        # JSON has no NaN/Infinity in valid results; direct equality is right
        return a == b
    return a == b


def _path_key(path: str, key: Any) -> str:
    if isinstance(key, str) and re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", key):
        return f"{path}.{key}"
    return f"{path}[{json.dumps(key, ensure_ascii=True)}]"


def iter_differences(a: Any, b: Any, path: str = "$") -> Iterator[dict]:
    ta, tb = _json_type(a), _json_type(b)
    if ta != tb:
        yield {"path": path, "oracle": a, "rust": b}
        return
    if isinstance(a, dict):
        for key in a:
            if key not in b:
                yield {"path": _path_key(path, key), "oracle": a[key], "rust": "<missing>"}
        for key in b:
            if key not in a:
                yield {"path": _path_key(path, key), "oracle": "<missing>", "rust": b[key]}
        for key in a:
            if key in b:
                yield from iter_differences(a[key], b[key], _path_key(path, key))
        return
    if isinstance(a, list):
        common = min(len(a), len(b))
        for idx in range(common):
            yield from iter_differences(a[idx], b[idx], f"{path}[{idx}]")
        if len(a) != len(b):
            yield {
                "path": f"{path}.length",
                "oracle": len(a),
                "rust": len(b),
            }
        return
    if not values_equal(a, b):
        yield {"path": path, "oracle": a, "rust": b}


def _preview(value: Any, limit: int = 1200) -> Any:
    try:
        rendered = json.dumps(value, ensure_ascii=True)
    except Exception:
        return repr(value)
    if len(rendered) <= limit:
        return value
    return rendered[:limit] + "...<truncated>"


def compare_results(oracle: Any, rust: Any, limit: int = 25) -> Tuple[List[dict], int]:
    """Return (first `limit` divergences with value previews, total count)."""
    collected: List[dict] = []
    total = 0
    for diff in iter_differences(oracle, rust):
        total += 1
        if len(collected) < limit:
            collected.append(
                {
                    "path": diff["path"],
                    "oracle": _preview(diff["oracle"]),
                    "rust": _preview(diff["rust"]),
                }
            )
    return collected, total
