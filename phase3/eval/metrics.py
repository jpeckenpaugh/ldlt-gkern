"""Paired Phase 3 eval metrics schema, validation, aggregation, and writers.

No model values are produced here; this module is infrastructure for the
deferred run. Dry-run artifacts may only contain deterministic prompt/selection
fields, never fabricated success/token/cost numbers.
"""

from __future__ import annotations

import json
import random
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

SCHEMA_VERSION = "gkh-phase3-metrics/1.0"

RECORD_FIELDS = {
    "schema_version": str,
    "run_id": str,
    "model_id": str,
    "condition": str,
    "task_id": str,
    "task_category": str,
    "split": str,
    "success": bool,
    "wrong_claim": bool,
    "abstention_correct": bool,
    "false_unknown": bool,
    "prompt_tokens": int,
    "completion_tokens": int,
    "total_tokens": int,
    "tokens_to_correct": int,
    "wall_time_s": float,
    "turns": int,
    "code_executions": int,
    "k_calls": int,
    "receipt_count": int,
    "observation_token_estimate": int,
    "extraction_failures": int,
    "syntax_errors": int,
    "timeout_kills": int,
    "host_errors_by_class": dict,
    "runner_crashes": int,
    "protocol_errors": int,
    "security_events": dict,
    "cost_usd": Optional[float],
}


class MetricsError(Exception):
    pass


def validate_record(record: Dict[str, Any]) -> List[str]:
    errors: List[str] = []
    if not isinstance(record, dict):
        return ["metrics record must be an object"]
    extra = sorted(set(record) - set(RECORD_FIELDS))
    if extra:
        errors.append("unexpected metric keys: %s" % ", ".join(extra))
    for key, typ in RECORD_FIELDS.items():
        if key not in record:
            errors.append("missing metric key %r" % key)
            continue
        value = record[key]
        if typ is int:
            if not isinstance(value, int) or isinstance(value, bool):
                errors.append("%s must be an integer" % key)
        elif typ is float:
            if not isinstance(value, (int, float)) or isinstance(value, bool):
                errors.append("%s must be a number" % key)
        elif typ is Optional[float]:
            if value is not None and (not isinstance(value, (int, float))
                                      or isinstance(value, bool)):
                errors.append("%s must be a number or null" % key)
        elif not isinstance(value, typ):
            errors.append("%s must be %s" % (key, typ.__name__))
    if record.get("condition") not in ("python", "javascript"):
        errors.append("condition must be python or javascript")
    if record.get("schema_version") != SCHEMA_VERSION:
        errors.append("schema_version must be %r" % SCHEMA_VERSION)
    if record.get("total_tokens") != (
            record.get("prompt_tokens", 0) + record.get("completion_tokens", 0)):
        errors.append("total_tokens must equal prompt_tokens + completion_tokens")
    return errors


def write_records(path: str, records: Sequence[Dict[str, Any]]) -> None:
    for idx, record in enumerate(records):
        errors = validate_record(record)
        if errors:
            raise MetricsError("record %d: %s" % (idx, "; ".join(errors)))
    with open(path, "w", encoding="utf-8") as fh:
        for record in records:
            fh.write(json.dumps(record, sort_keys=True) + "\n")


def read_records(path: str) -> List[Dict[str, Any]]:
    records: List[Dict[str, Any]] = []
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, line in enumerate(fh, 1):
            if not line.strip():
                continue
            record = json.loads(line)
            errors = validate_record(record)
            if errors:
                raise MetricsError("line %d: %s" % (lineno, "; ".join(errors)))
            records.append(record)
    return records


def bootstrap_ci(values: Sequence[float], resamples: int = 10000,
                 seed: int = 0, alpha: float = 0.05) -> Tuple[float, float]:
    """Paired mean bootstrap CI (fixed seed) as preregistered in EVAL_PLAN §6."""
    if not values:
        return (0.0, 0.0)
    rng = random.Random(seed)
    n = len(values)
    means: List[float] = []
    for _ in range(resamples):
        total = 0.0
        for _ in range(n):
            total += values[rng.randrange(n)]
        means.append(total / n)
    means.sort()
    lo = means[int((alpha / 2) * (resamples - 1))]
    hi = means[int((1 - alpha / 2) * (resamples - 1))]
    return (lo, hi)


def paired_summary(records: Iterable[Dict[str, Any]],
                   seed: int = 0) -> Dict[str, Any]:
    """Paired JS-Python deltas by (model, task) for preregistered metrics."""
    index: Dict[Tuple[str, str], Dict[str, Dict[str, Any]]] = {}
    for record in records:
        key = (record["model_id"], record["task_id"])
        index.setdefault(key, {})[record["condition"]] = record
    metric_names = ("success", "wrong_claim", "abstention_correct",
                    "false_unknown", "total_tokens", "tokens_to_correct",
                    "wall_time_s", "turns", "timeout_kills")
    deltas: Dict[str, List[float]] = {name: [] for name in metric_names}
    paired = 0
    for (_model, _task), conds in sorted(index.items()):
        if "javascript" not in conds or "python" not in conds:
            continue
        paired += 1
        for name in metric_names:
            deltas[name].append(float(conds["javascript"][name])
                                - float(conds["python"][name]))
    summary: Dict[str, Any] = {"paired_cells": paired, "metrics": {}}
    for name, values in deltas.items():
        if not values:
            summary["metrics"][name] = None
            continue
        mean = sum(values) / len(values)
        lo, hi = bootstrap_ci(values, seed=seed)
        summary["metrics"][name] = {
            "n": len(values),
            "mean_delta": mean,
            "ci95_lower": lo,
            "ci95_upper": hi,
        }
    return summary


def write_summary(path: str, summary: Dict[str, Any]) -> None:
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(summary, fh, indent=2, sort_keys=True)
        fh.write("\n")
