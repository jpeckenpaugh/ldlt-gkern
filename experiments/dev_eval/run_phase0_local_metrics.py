#!/usr/bin/env python3
"""Deterministic local Phase 0 dev-eval measurements (no LLM required).

Counts and classifies development tasks, checks runtime availability, verifies
file hashes (including the sealed task file hash only), and honestly probes
OpenAI-compatible endpoint configuration without printing secret values.

Writes a JSON summary to experiments/dev_eval/local_metrics.json.
Stdlib-only and compatible with Python 3.9+.
"""

import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
TASKS_PATH = REPO_ROOT / "experiments/dev_eval/tasks.json"
CONFIG_PATH = REPO_ROOT / "experiments/configs/phase0-dev-eval.json"
SEALED_PATH = REPO_ROOT / "grounded-kernel/data/sealed_tasks/tasks.json"
OUT_PATH = REPO_ROOT / "experiments/dev_eval/local_metrics.json"

EXPECTED_SEALED_SHA256 = "0cc34444ceb0e3878729cdaf61fb63784a6b0e8db3a46dfcfaac58f45e8fd003"
REQUIRED_ENV_VARS = ["GKH_LLM_BASE_URL", "GKH_LLM_API_KEY", "GKH_LLM_MODEL"]


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def command_version(cmd, args=None):
    exe = shutil.which(cmd)
    if not exe:
        return {"available": False, "path": None, "version": None}
    try:
        proc = subprocess.run(
            [exe] + (args or ["--version"]),
            capture_output=True,
            text=True,
            timeout=10,
        )
        version = (proc.stdout or proc.stderr).strip().splitlines()[0] if (proc.stdout or proc.stderr).strip() else None
        return {"available": proc.returncode == 0, "path": exe, "version": version}
    except Exception as exc:
        return {"available": False, "path": exe, "version": None, "error": str(exc)}


def parse_major_version(version_text):
    if not version_text:
        return None
    cleaned = version_text.lstrip("v")
    parts = []
    for piece in cleaned.split("."):
        digits = ""
        for ch in piece:
            if ch.isdigit():
                digits += ch
            else:
                break
        if not digits:
            break
        parts.append(int(digits))
    return parts[0] if parts else None


def safe_url(url):
    try:
        parsed = urllib.parse.urlsplit(url)
        host = parsed.hostname or ""
        if parsed.port:
            host = "{}:{}".format(host, parsed.port)
        return urllib.parse.urlunsplit((parsed.scheme, host, parsed.path.rstrip("/"), "", ""))
    except Exception:
        return "<unparseable-url>"


def validate_endpoint():
    presence = {name: ("set" if os.environ.get(name, "").strip() else "unset") for name in REQUIRED_ENV_VARS}
    missing = [name for name in REQUIRED_ENV_VARS if presence[name] == "unset"]
    present = [name for name in REQUIRED_ENV_VARS if presence[name] == "set"]

    result = {
        "required_env_vars": REQUIRED_ENV_VARS,
        "environment_presence": presence,
        "missing_env_vars": missing,
        "status": "UNAVAILABLE",
        "reason": None,
        "health_probe": None,
        "model_id": None,
    }
    if missing:
        result["reason"] = "No OpenAI-compatible endpoint configured; missing environment variables: {}.".format(
            ", ".join(missing)
        )
        return result

    base_url = os.environ["GKH_LLM_BASE_URL"].strip()
    api_key = os.environ["GKH_LLM_API_KEY"].strip()
    model = os.environ["GKH_LLM_MODEL"].strip()
    result["model_id"] = model
    if not (base_url.startswith("http://") or base_url.startswith("https://")):
        result["reason"] = "GKH_LLM_BASE_URL is set but is not an http(s) URL."
        return result

    probe_url = base_url.rstrip("/") + "/models"
    safe_probe = safe_url(probe_url)
    req = urllib.request.Request(
        probe_url,
        headers={"Authorization": "Bearer {}".format(api_key), "User-Agent": "phase0-dev-eval/1.0"},
        method="GET",
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            status_code = getattr(resp, "status", resp.getcode())
            result["health_probe"] = {"url": safe_probe, "http_status": status_code}
            if 200 <= status_code < 300:
                result["status"] = "AVAILABLE"
                result["reason"] = "OpenAI-compatible endpoint health probe succeeded (GET /models)."
            else:
                result["reason"] = "Endpoint health probe returned HTTP {}.".format(status_code)
    except urllib.error.HTTPError as exc:
        result["health_probe"] = {"url": safe_probe, "http_status": exc.code}
        result["reason"] = "Endpoint health probe failed with HTTP {}.".format(exc.code)
    except Exception as exc:
        result["health_probe"] = {"url": safe_probe, "http_status": None}
        result["reason"] = "Endpoint health probe failed: {}: {}.".format(type(exc).__name__, str(exc)[:160])
    return result


def main():
    tasks_doc = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
    config = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
    tasks = tasks_doc["tasks"]

    category_counts = {}
    method_counts = {}
    for task in tasks:
        category = task["category"]
        method = task["verification"]["method"]
        category_counts[category] = category_counts.get(category, 0) + 1
        method_counts[method] = method_counts.get(method, 0) + 1

    tasks_sha = sha256_file(TASKS_PATH)
    config_sha = sha256_file(CONFIG_PATH)
    sealed_sha = sha256_file(SEALED_PATH)

    python_version = platform.python_version()
    node_info = command_version("node")
    node_major = parse_major_version(node_info.get("version"))
    venv_python = REPO_ROOT / "grounded-kernel/.venv/bin/python"
    runtime_checks = {
        "python3": {
            "available": True,
            "version": python_version,
            "meets_python_3_9_minimum": sys.version_info >= (3, 9),
            "path": sys.executable,
        },
        "node": {
            "available": node_info.get("available", False),
            "version": node_info.get("version"),
            "meets_node_18_minimum": bool(node_major is not None and node_major >= 18),
            "path": node_info.get("path"),
        },
        "grounded_kernel_venv_python": {
            "available": venv_python.exists(),
            "path": "grounded-kernel/.venv/bin/python",
        },
    }

    endpoint = validate_endpoint()
    baseline_status = endpoint["status"]
    baseline_reason = endpoint["reason"]

    fixture_files_total = sum(len(t.get("input", {}).get("fixtures", {})) for t in tasks)
    fixture_task_count = sum(1 for t in tasks if t.get("input", {}).get("fixtures"))

    summary = {
        "schema_version": "1.0",
        "generated_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "eval_set": {
            "id": tasks_doc["task_set_id"],
            "version": tasks_doc["task_set_version"],
            "split": tasks_doc["split"],
            "tasks_file": "experiments/dev_eval/tasks.json",
            "tasks_sha256": tasks_sha,
            "config_file": "experiments/configs/phase0-dev-eval.json",
            "config_sha256": config_sha,
            "tasks_hash_matches_config": tasks_sha == config["eval_set"]["task_file_sha256"],
        },
        "sealed_hash_check": {
            "file": "grounded-kernel/data/sealed_tasks/tasks.json",
            "expected_sha256": EXPECTED_SEALED_SHA256,
            "actual_sha256": sealed_sha,
            "matches": sealed_sha == EXPECTED_SEALED_SHA256,
            "contents_inspected": False,
        },
        "deterministic_local_counts": {
            "total_tasks": len(tasks),
            "mechanically_checkable": sum(
                1 for t in tasks if t.get("verification", {}).get("mechanically_checkable") is True
            ),
            "llm_required": sum(1 for t in tasks if t.get("requires_llm") is True),
            "negative_probes": sum(1 for t in tasks if t.get("category") == "negative_probe"),
            "js_ts_relevant": sum(
                1 for t in tasks if "js-ts" in t.get("tags", []) or t.get("category") == "js_ts_code_edit"
            ),
            "gcot_behavior_probes": sum(1 for t in tasks if t.get("category") == "gcot_behavior_probe"),
            "categories": dict(sorted(category_counts.items())),
            "verification_methods": dict(sorted(method_counts.items())),
            "fixture_task_count": fixture_task_count,
            "fixture_files_total": fixture_files_total,
            "local_runnable_without_llm": sum(1 for t in tasks if t.get("requires_llm") is False),
        },
        "runtime_checks": runtime_checks,
        "endpoint_validation": endpoint,
        "model_baseline": {
            "status": baseline_status,
            "reason": baseline_reason,
            "baseline_scores": None,
            "note": "Deterministic local script. LLM-dependent success/wrong-claim/token/latency/cost metrics remain pending until a healthy endpoint is configured and a baseline run is executed.",
        },
    }

    OUT_PATH.write_text(
        json.dumps(summary, sort_keys=True, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )

    counts = summary["deterministic_local_counts"]
    print("Phase 0 local metrics (deterministic, no LLM)")
    print("==============================================")
    print("tasks: total={} mechanically_checkable={} llm_required={} negative_probes={} js_ts={} gcot={}".format(
        counts["total_tasks"],
        counts["mechanically_checkable"],
        counts["llm_required"],
        counts["negative_probes"],
        counts["js_ts_relevant"],
        counts["gcot_behavior_probes"],
    ))
    print("categories: {}".format(json.dumps(counts["categories"], sort_keys=True)))
    print("verification_methods: {}".format(json.dumps(counts["verification_methods"], sort_keys=True)))
    print("fixtures: {} files across {} tasks".format(counts["fixture_files_total"], counts["fixture_task_count"]))
    print("runtime python3: available={} version={} meets>=3.9={}".format(
        runtime_checks["python3"]["available"], python_version, runtime_checks["python3"]["meets_python_3_9_minimum"]
    ))
    print("runtime node: available={} version={} meets>=18={}".format(
        runtime_checks["node"]["available"],
        runtime_checks["node"]["version"],
        runtime_checks["node"]["meets_node_18_minimum"],
    ))
    print("runtime grounded_kernel venv python: available={}".format(
        runtime_checks["grounded_kernel_venv_python"]["available"]
    ))
    print("hashes: tasks_matches_config={} sealed_hash_matches={}".format(
        summary["eval_set"]["tasks_hash_matches_config"], summary["sealed_hash_check"]["matches"]
    ))
    print("model_baseline: status={} reason={}".format(baseline_status, baseline_reason))
    print("wrote {}".format(OUT_PATH.relative_to(REPO_ROOT)))

    if not summary["eval_set"]["tasks_hash_matches_config"] or not summary["sealed_hash_check"]["matches"]:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
