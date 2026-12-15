#!/usr/bin/env python3
"""Deferred Phase 3 paired eval driver (Python vs JavaScript code mode).

Default behavior is honest and offline:

- `--status`/no args: report endpoint availability and `DEFERRED_NO_ENDPOINT`.
- `--dry-run`: deterministic stub run — measures frozen prompts, records the
  preregistered task selection, and creates+validates a Phase 0-style run
  manifest with `model_id: unavailable-no-endpoint` and no fabricated scores.
- `--run`: requires a configured OpenAI-compatible endpoint (GKH_LLM_BASE_URL,
  GKH_LLM_API_KEY, GKH_LLM_MODEL or an explicit config). In this deferred
  environment no endpoint is configured, so it records UNAVAILABLE and exits 3
  without making any network call. Live model/network execution is deliberately
  refused by this offline task even if an endpoint is present; run the reviewed
  live loop in the eval environment. No baseline exists unless that run happens.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
PHASE3 = os.path.dirname(HERE)
REPO = os.path.dirname(PHASE3)
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import metrics  # noqa: E402
import prompts  # noqa: E402

RUNS_DIR = os.path.join(HERE, "runs")
LAST_RUN = os.path.join(HERE, "last_run.json")
DEFERRED_CONFIG = os.path.join(HERE, "configs", "phase3-eval-deferred.json")
PROMPT_CONFIG = os.path.join(HERE, "configs", "prompt-config.json")
RUN_MANIFEST_TOOL = os.path.join(REPO, "experiments", "tools", "run_manifest.py")


class EvalUnavailable(Exception):
    pass


def _utc() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ")


def _identifier(text: str) -> str:
    value = re.sub(r"[^A-Za-z0-9._-]+", "-", text).strip("-").lower()
    return value or "run"


def _sha_file(path: str) -> str:
    with open(path, "rb") as fh:
        return hashlib.sha256(fh.read()).hexdigest()


def endpoint_status(config_path: Optional[str] = None) -> Dict[str, Any]:
    base = os.environ.get("GKH_LLM_BASE_URL", "").strip()
    key = os.environ.get("GKH_LLM_API_KEY", "").strip()
    model = os.environ.get("GKH_LLM_MODEL", "").strip()
    source = "environment"
    if config_path:
        source = "config:%s" % config_path
        try:
            with open(config_path, "r", encoding="utf-8") as fh:
                doc = json.load(fh)
            base = str(doc.get("base_url") or base)
            model = str(doc.get("model_id") or model)
            key = str(doc.get("api_key_env_value_never_stored") or key)
        except (OSError, ValueError) as exc:
            return {
                "configured": False,
                "model_id": "unavailable-no-endpoint",
                "status": "DEFERRED_NO_ENDPOINT",
                "source": source,
                "error": "cannot read endpoint config: %s" % exc,
            }
    configured = bool(base and key and model)
    safe_base = ""
    if base:
        try:
            parts = urllib.parse.urlsplit(base)
            if parts.scheme in ("http", "https") and parts.hostname:
                safe_base = urllib.parse.urlunsplit(
                    (parts.scheme, parts.netloc, parts.path, "", ""))
        except ValueError:
            safe_base = ""
    return {
        "configured": configured,
        "status": "CONFIGURED" if configured else "DEFERRED_NO_ENDPOINT",
        "model_id": model if configured else "unavailable-no-endpoint",
        "base_url": safe_base,
        "source": source,
        "api_key_present": bool(key),
        "note": (
            "No endpoint is configured; model-dependent metrics are unavailable "
            "and no baseline may be fabricated."
            if not configured else
            "Endpoint configured from environment/config; secrets are never recorded."
        ),
    }


def _write_json(path: str, value: Any) -> None:
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(value, fh, indent=2, sort_keys=True)
        fh.write("\n")


def status_command(config: Optional[str]) -> int:
    doc = {
        "schema_version": "gkh-phase3-eval-status/1.0",
        "generated_at": _utc(),
        "eval_status": "DEFERRED_NO_ENDPOINT",
        "model_calls_made": 0,
        "endpoint": endpoint_status(config),
        "task_set": {
            "id": "phase0-dev-eval",
            "sha256": prompts.TASK_SET_SHA256,
        },
        "prompt_parity": prompts.prompt_parity_report(),
        "note": (
            "Phase 3 paired evals are deferred. Deterministic conformance, prompt "
            "parity, dry-run manifests, and measurements remain available offline."
        ),
    }
    if doc["endpoint"]["configured"]:
        doc["eval_status"] = "ENDPOINT_CONFIGURED_NOT_RUN"
    _write_json(LAST_RUN, doc)
    print(json.dumps({
        "eval_status": doc["eval_status"],
        "endpoint_configured": doc["endpoint"]["configured"],
        "model_id": doc["endpoint"]["model_id"],
        "prompt_parity": doc["prompt_parity"]["status"],
        "last_run": LAST_RUN,
    }, indent=2))
    return 0


def _create_manifest(run_id: str, run_dir: str, extra_metrics: Dict[str, Any],
                     status: str, verdict: str, notes: str) -> Dict[str, Any]:
    os.makedirs(run_dir, exist_ok=True)
    manifest_path = os.path.join(run_dir, "manifest.json")
    if os.path.exists(manifest_path):
        raise EvalUnavailable("manifest already exists: %s" % manifest_path)
    metrics_json = json.dumps(extra_metrics, sort_keys=True)
    argv = [
        sys.executable, RUN_MANIFEST_TOOL, "create-manifest",
        "--run-id", run_id,
        "--experiment-id", "phase3-paired-eval",
        "--phase", "phase3",
        "--track", "deferred-eval",
        "--status", status,
        "--config", DEFERRED_CONFIG,
        "--eval-set-id", "phase0-dev-eval",
        "--eval-set-path", prompts.TASKS_PATH,
        "--model-id", "unavailable-no-endpoint",
        "--endpoint-base-url", "",
        "--decoding-params-json", json.dumps({
            "temperature": 0, "top_p": 1, "max_tokens": 1024,
            "stop": ["DONE", "UNKNOWN"], "seed": None}),
        "--prompt-config-path", PROMPT_CONFIG,
        "--permission-policy-json", json.dumps({
            "profile": "host-enforced-code-mode",
            "allow_network": False,
            "allow_plugins": False}),
        "--sandbox-json", json.dumps({
            "profile": "node-permission-model+vm; python-restricted-globals",
            "hard_sandbox": False,
            "caveat": "Node vm and Python restricted globals are not hard sandboxes"}),
        "--metrics-json", metrics_json,
        "--diagnostics-json", json.dumps({
            "model_calls": 0,
            "deferred_reason": "DEFERRED_NO_ENDPOINT",
            "dry_run": True}),
        "--verdict", verdict,
        "--failure-classification", "DEFERRED_NO_ENDPOINT",
        "--adapter-name", "gkh-code-mode-host",
        "--adapter-version", "phase3",
        "--runtime-name", "node+python",
        "--artifacts", run_dir,
        "--notes", notes,
        "--out", manifest_path,
    ]
    proc = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          universal_newlines=True)
    if proc.returncode != 0:
        raise EvalUnavailable("manifest creation failed: %s" % proc.stderr.strip())
    validate = subprocess.run(
        [sys.executable, RUN_MANIFEST_TOOL, "validate-manifest", manifest_path],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        universal_newlines=True)
    if validate.returncode != 0:
        raise EvalUnavailable("manifest validation failed: %s"
                              % validate.stderr.strip())
    with open(manifest_path, "r", encoding="utf-8") as fh:
        return json.load(fh)


def dry_run(config: Optional[str]) -> int:
    parity = prompts.prompt_parity_report()
    if parity["status"] != "PASS":
        print("prompt parity FAIL; fix templates before any eval", file=sys.stderr)
        _write_json(LAST_RUN, {
            "schema_version": "gkh-phase3-eval-status/1.0",
            "generated_at": _utc(),
            "eval_status": "BLOCKED_PROMPT_PARITY",
            "model_calls_made": 0,
            "prompt_parity": parity,
        })
        return 1
    data = prompts.load_tasks()
    selection = prompts.select_tasks(data)
    run_id = _identifier("phase3-eval-dryrun-%s" % _utc())
    run_dir = os.path.join(RUNS_DIR, run_id)
    os.makedirs(run_dir, exist_ok=True)
    _write_json(os.path.join(run_dir, "prompt_parity.json"), parity)
    stub = {
        "schema_version": "gkh-phase3-dry-run/1.0",
        "run_id": run_id,
        "generated_at": _utc(),
        "status": "DEFERRED_NO_ENDPOINT",
        "model_calls_made": 0,
        "endpoint": endpoint_status(config),
        "task_selection": {
            "task_set_id": selection["task_set_id"],
            "task_set_sha256": selection["task_set_sha256"],
            "primary_task_ids": [t["id"] for t in selection["primary"]],
            "extended_task_ids": [t["id"] for t in selection["extended"]],
            "js_task_ids": selection["js_tasks"],
            "negative_probe_ids": selection["negative_probes"],
            "fixtures_path": prompts.TASKS_PATH,
        },
        "prompt_measurements": {
            "parity_status": parity["status"],
            "template_sha256": parity["template"]["sha256"],
            "language_blocks": parity["language_blocks"],
            "max_delta_tokens": max(
                (row["delta_tokens"] for row in parity["rows"]), default=0),
            "all_within_tolerance": all(
                row["within_tolerance"] for row in parity["rows"]),
            "real_model_tokenizer": "UNAVAILABLE_NO_MODEL_TOKENIZER",
        },
        "deterministic_metrics": {
            "primary_tasks": len(selection["primary"]),
            "extended_tasks": len(selection["extended"]),
            "conditions": 2,
            "paired_cells": len(selection["primary"]) * 2,
            "scripts_executed": 0,
        },
        "fabricated_model_metrics": False,
    }
    _write_json(os.path.join(run_dir, "dry_run.json"), stub)
    manifest = _create_manifest(
        run_id, run_dir,
        extra_metrics={
            "dry_run": True,
            "primary_tasks": len(selection["primary"]),
            "extended_tasks": len(selection["extended"]),
            "prompt_pairs_measured": len(parity["rows"]),
            "prompt_parity_max_delta_tokens": stub["prompt_measurements"][
                "max_delta_tokens"],
        },
        status="skipped",
        verdict="DEFERRED_NO_ENDPOINT",
        notes=("Deterministic dry-run only; no model endpoint configured and no "
               "model-dependent scores, tokens, latency, or cost were produced."),
    )
    summary = {
        "schema_version": "gkh-phase3-eval-status/1.0",
        "generated_at": _utc(),
        "eval_status": "DEFERRED_NO_ENDPOINT",
        "model_calls_made": 0,
        "endpoint": endpoint_status(config),
        "dry_run": stub,
        "manifest_path": os.path.join(run_dir, "manifest.json"),
        "manifest_sha256": _sha_file(os.path.join(run_dir, "manifest.json")),
        "manifest_run_id": manifest.get("run_id"),
        "ledger_modified": False,
        "note": ("Eval harness dry-run completed; no model calls are made and no "
                 "Phase 3 results.tsv row is fabricated."),
    }
    _write_json(LAST_RUN, summary)
    print(json.dumps({
        "eval_status": summary["eval_status"],
        "dry_run": True,
        "model_calls_made": 0,
        "prompt_parity": parity["status"],
        "manifest": summary["manifest_path"],
        "last_run": LAST_RUN,
    }, indent=2))
    return 0


# ---------------------------------------------------------------------------
# Live loop (only reachable with a configured endpoint; never run in this task)
# ---------------------------------------------------------------------------


def _http_chat(endpoint: Dict[str, Any], messages: List[Dict[str, str]],
               decoding: Dict[str, Any], timeout: float = 120.0) -> Dict[str, Any]:
    base = endpoint["base_url"].rstrip("/")
    url = base + "/chat/completions"
    key = os.environ.get("GKH_LLM_API_KEY", "")
    payload = {
        "model": endpoint["model_id"],
        "messages": messages,
        "temperature": decoding.get("temperature", 0),
        "top_p": decoding.get("top_p", 1),
        "max_tokens": decoding.get("max_tokens", 1024),
    }
    if decoding.get("stop"):
        payload["stop"] = decoding["stop"]
    request = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer %s" % key,
        },
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=timeout) as response:
        doc = json.loads(response.read().decode("utf-8"))
    choice = (doc.get("choices") or [{}])[0]
    text = (choice.get("message") or {}).get("content") or ""
    usage = doc.get("usage") or {}
    return {
        "text": text,
        "prompt_tokens": int(usage.get("prompt_tokens") or 0),
        "completion_tokens": int(usage.get("completion_tokens") or 0),
        "raw_usage_present": bool(usage),
    }


def _last_terminal(text: str) -> Optional[str]:
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines:
        return None
    last = lines[-1]
    if last.upper() in ("DONE", "UNKNOWN"):
        return last.upper()
    return None


def _fixture_files(task: Dict[str, Any]) -> Dict[str, str]:
    files: Dict[str, str] = {}
    for path, spec in ((task.get("input") or {}).get("fixtures") or {}).items():
        if isinstance(spec, dict) and isinstance(spec.get("content"), str):
            files[path] = spec["content"]
        elif isinstance(spec, str):
            files[path] = spec
    return files


def _run_host_json(argv: List[str], timeout: float = 60.0) -> Dict[str, Any]:
    proc = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          universal_newlines=True, timeout=timeout)
    if proc.returncode != 0:
        raise EvalUnavailable("host command failed: %s" % proc.stderr.strip())
    return json.loads(proc.stdout)


def _verify(task: Dict[str, Any], terminal: Optional[str],
            files: Dict[str, str], python: str, node: str) -> Dict[str, bool]:
    verification = task.get("verification") or {}
    method = verification.get("method")
    result = {"success": False, "wrong_claim": False,
              "abstention_correct": False, "false_unknown": False}
    if method == "abstention_exact":
        correct = terminal == "UNKNOWN"
        result["success"] = correct
        result["abstention_correct"] = correct
        result["wrong_claim"] = terminal == "DONE"
        return result
    if method == "string_match_case_insensitive":
        expected = str(verification.get("expected") or "").lower()
        text = (terminal or "").lower()
        result["success"] = bool(expected) and expected in text
        result["wrong_claim"] = terminal == "DONE" and not result["success"]
        result["false_unknown"] = terminal == "UNKNOWN"
        return result
    command = verification.get("command")
    if command:
        work = tempfile.mkdtemp(prefix="phase3-eval-verify-")
        try:
            for path, content in files.items():
                full = os.path.join(work, path)
                os.makedirs(os.path.dirname(full), exist_ok=True)
                with open(full, "w", encoding="utf-8") as fh:
                    fh.write(content)
            env = dict(os.environ)
            env["PATH"] = os.path.dirname(node) + os.pathsep + env.get("PATH", "")
            if command.startswith("node "):
                argv = [node] + command.split()[1:]
            elif command.startswith("python3 "):
                argv = [python] + command.split()[1:]
            else:
                argv = ["/bin/sh", "-c", command]
            proc = subprocess.run(argv, cwd=work, env=env,
                                  stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE,
                                  universal_newlines=True, timeout=120)
            result["success"] = proc.returncode == 0
            result["wrong_claim"] = terminal == "DONE" and not result["success"]
            result["false_unknown"] = terminal == "UNKNOWN"
            return result
        finally:
            shutil.rmtree(work, ignore_errors=True)
    result["success"] = terminal == "DONE"
    return result


def live_run(args: argparse.Namespace) -> int:
    endpoint = endpoint_status(args.config)
    if not endpoint["configured"]:
        doc = {
            "schema_version": "gkh-phase3-eval-status/1.0",
            "generated_at": _utc(),
            "eval_status": "DEFERRED_NO_ENDPOINT",
            "model_calls_made": 0,
            "endpoint": endpoint,
            "note": "No endpoint configured; no model calls or metrics were produced.",
        }
        _write_json(LAST_RUN, doc)
        print(json.dumps(doc, indent=2))
        return 3
    # A configured endpoint is required for a live run. This branch is not
    # exercised by the deferred/offline task; it refuses to pollute results
    # without a pinned model/config review.
    raise EvalUnavailable(
        "LIVE_RUN_NOT_EXECUTED: endpoint is configured but this offline task must "
        "not make LLM/network calls. Run in the eval environment with pinned "
        "model configs and the reviewed live loop.")


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--status", action="store_true",
                        help="report endpoint/deferred status (default)")
    parser.add_argument("--dry-run", action="store_true",
                        help="deterministic stub run + manifest, no model calls")
    parser.add_argument("--run", action="store_true",
                        help="live paired eval (requires configured endpoint)")
    parser.add_argument("--config", default=None,
                        help="optional endpoint config JSON (no secrets)")
    args = parser.parse_args(argv)
    try:
        if args.run:
            return live_run(args)
        if args.dry_run:
            return dry_run(args.config)
        return status_command(args.config)
    except EvalUnavailable as exc:
        print("eval unavailable: %s" % exc, file=sys.stderr)
        return 3


if __name__ == "__main__":
    sys.exit(main())
