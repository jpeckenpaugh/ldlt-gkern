#!/usr/bin/env python3
"""Golden conformance runner for the Python GKH oracle.

Standard-library only. Run with the oracle venv Python:

    grounded-kernel/.venv/bin/python experiments/conformance/runner.py

The runner puts ``grounded-kernel/src`` at the front of ``sys.path`` and executes
each JSON fixture's input against the real Python implementation. Volatile
fields (timestamps, temp paths, subprocess durations/hashes) are normalized
deterministically. ``--regenerate`` re-captures every expected value from the
oracle; normal mode compares and fails on any mismatch.

Exit codes: 0 all cases pass (or SKIP recorded honestly without failure),
1 at least one case fails, 2 runner/setup error.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import hashlib
import importlib
import io
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PARENT = HERE.parent.parent
ORACLE_SRC = PARENT / "grounded-kernel" / "src"
CASES_DIR = HERE / "cases"

if not ORACLE_SRC.is_dir():
    print(f"oracle source not found: {ORACLE_SRC}", file=sys.stderr)
    sys.exit(2)
sys.path.insert(0, str(ORACLE_SRC))

ISO_RE = re.compile(
    r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})"
)
HEX64_RE = re.compile(r"\b[0-9a-f]{64}\b")
TMP_TOKENS = ("<TMP>",)


def norm_str(value: str) -> str:
    for token in TMP_TOKENS:
        value = value.replace(token, "<TMP>")
    value = ISO_RE.sub("<TIMESTAMP>", value)
    return value


def norm_value(value, tmp_root: str | None = None):
    if isinstance(value, str):
        if tmp_root:
            value = value.replace(tmp_root, "<TMP>")
            try:
                real = str(Path(tmp_root).resolve())
                value = value.replace(real, "<TMP>")
            except OSError:
                pass
        return norm_str(value)
    if isinstance(value, list):
        return [norm_value(v, tmp_root) for v in value]
    if isinstance(value, tuple):
        return [norm_value(v, tmp_root) for v in value]
    if isinstance(value, dict):
        return {str(k): norm_value(v, tmp_root) for k, v in value.items()}
    return value


def canonical_hash(body: dict) -> str:
    canonical = json.dumps(body, separators=(",", ":"), sort_keys=True)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def receipt_hash_valid(receipt) -> bool:
    d = receipt.to_dict()
    if not d["sha256"]:
        return False
    body = dict(d)
    prev = d["prev_sha256"]
    body["sha256"] = ""
    body["prev_sha256"] = prev
    return canonical_hash(body) == d["sha256"]


def summarize_receipt(receipt, tmp_root: str | None = None, normalize_duration: bool = True):
    d = receipt.to_dict()
    raw_hash = d["sha256"]
    if raw_hash:
        d["sha256"] = "<SHA256>" if receipt_hash_valid(receipt) else "INVALID"
    if d["prev_sha256"]:
        d["prev_sha256"] = "<SHA256>"
    if normalize_duration:
        d["duration_ms"] = "<DURATION>"
    return {
        "receipt": norm_value(d, tmp_root),
        "hash_sealed": bool(raw_hash),
        "hash_valid": receipt_hash_valid(receipt) if raw_hash else None,
    }


def summarize_response(resp, tmp_root: str | None = None, include_str: bool = False):
    data = resp.to_dict()
    hash_validity = []
    commands = data.get("provenance", {}).get("commands", [])
    for raw_cmd, receipt in zip(commands, resp.receipts):
        raw_hash = raw_cmd.get("sha256", "")
        if raw_hash:
            valid = receipt_hash_valid(receipt)
            hash_validity.append(valid)
            raw_cmd["sha256"] = "<SHA256>" if valid else "INVALID"
            # Sealed receipts come from real subprocess execution; wall-clock
            # duration_ms varies with host load. In-process receipts are
            # unsealed and carry a deterministic constant duration_ms=1, which
            # stays pinned.
            raw_cmd["duration_ms"] = "<DURATION>"
        else:
            hash_validity.append(None)
            raw_cmd["sha256"] = ""
        if raw_cmd.get("prev_sha256"):
            raw_cmd["prev_sha256"] = "<SHA256>"
    out = {
        "dict": norm_value(data, tmp_root),
        "ok": resp.ok,
        "receipts_count": len(resp.receipts),
        "receipt_hash_validity": hash_validity,
        "repr": norm_value(repr(resp), tmp_root),
        "get_missing_default": resp.get("__definitely_missing__", "fallback"),
        "contains_payload_key": ("__definitely_missing__" in resp),
    }
    if include_str:
        out["str"] = norm_value(str(resp), tmp_root)
        out["slice_10"] = norm_value(resp[0:10], tmp_root)
    return out


# ---------------------------------------------------------------------------
# Case handlers. Each receives the fixture's "input" object and a fresh temp
# directory; returns a JSON-serializable normalized actual output.
# ---------------------------------------------------------------------------


def case_receipt_seal_deterministic(inp, tmp: Path):
    from grounded_kernel.receipts import CommandReceipt

    r = CommandReceipt(
        argv=tuple(inp["argv"]),
        cwd=inp["cwd"],
        returncode=inp["returncode"],
        stdout=inp["stdout"],
        stderr=inp["stderr"],
        started_at=inp["started_at"],
        duration_ms=inp["duration_ms"],
        timed_out=inp["timed_out"],
        stdin=inp["stdin"],
    )
    unsealed = r.to_dict()
    sealed = r.seal(inp["prev_sha256"])
    sealed_again = r.seal(inp["prev_sha256"])
    other_chain = r.seal("")
    return {
        "unsealed": norm_value(unsealed),
        "sealed": norm_value(sealed.to_dict()),
        "seal_is_deterministic": sealed.sha256 == sealed_again.sha256,
        "prev_chain_changes_hash": sealed.sha256 != other_chain.sha256,
        "hash_valid": receipt_hash_valid(sealed),
        "other_prev_sha256": other_chain.prev_sha256,
    }


def _run_receipt_case(inp, tmp: Path):
    from grounded_kernel.receipts import run_command

    kwargs = {
        "cwd": str(tmp),
        "timeout": inp.get("timeout", 10),
    }
    if "input_text" in inp:
        kwargs["input_text"] = inp["input_text"]
    if "env" in inp:
        kwargs["env"] = inp["env"]
    r = run_command(list(inp["argv"]), **kwargs)
    summary = summarize_receipt(r, str(tmp))
    return summary


def case_receipt_run_command_success(inp, tmp: Path):
    return _run_receipt_case(inp, tmp)


def case_receipt_run_command_stdin(inp, tmp: Path):
    return _run_receipt_case(inp, tmp)


def case_receipt_run_command_failure(inp, tmp: Path):
    return _run_receipt_case(inp, tmp)


def case_receipt_run_command_missing_executable(inp, tmp: Path):
    from grounded_kernel.errors import KernelError
    from grounded_kernel.receipts import run_command

    results = []
    for argv in inp["argvs"]:
        try:
            r = run_command(list(argv), cwd=str(tmp), timeout=5)
            results.append({"argv": argv, "unexpected_receipt": summarize_receipt(r, str(tmp))})
        except KernelError as exc:
            results.append({
                "argv": argv,
                "error_type": type(exc).__name__,
                "message": norm_value(str(exc), str(tmp)),
            })
    return {"results": results}


def case_receipt_run_command_timeout(inp, tmp: Path):
    return _run_receipt_case(inp, tmp)


def case_response_envelope_budget(inp, tmp: Path):
    from grounded_kernel.receipts import CommandReceipt
    from grounded_kernel.responses import make_response

    r = CommandReceipt(
        argv=("probe", "arg"),
        cwd="/fixture/cwd",
        returncode=0,
        stdout="ok",
        stderr="",
        started_at="2026-01-01T00:00:00+00:00",
        duration_ms=5,
    ).seal()
    outputs = []
    for budget in inp["budgets"]:
        payload = json.loads(json.dumps(inp["payload"]))
        resp = make_response(
            inp["verb"],
            payload,
            receipts=[r],
            dbs={"atheneum": "/fixture/atheneum.db"},
            git_head="deadbeef",
            budget=budget,
        )
        outputs.append({
            "budget": budget,
            "response": summarize_response(resp, None, include_str=True),
        })
    return {"responses": outputs}


def case_response_provenance_contract(inp, tmp: Path):
    from grounded_kernel.errors import KernelError
    from grounded_kernel.receipts import CommandReceipt
    from grounded_kernel.responses import Provenance, Response

    receipt = CommandReceipt(
        argv=("git", "status"),
        cwd=inp["receipt"]["cwd"],
        returncode=0,
        stdout="clean\n",
        stderr="",
        started_at=inp["receipt"]["started_at"],
        duration_ms=7,
    ).seal()

    errors = {}
    try:
        Provenance(commands=[], timestamp="", dbs={}, git_head=None)
    except KernelError as exc:
        errors["empty_timestamp"] = {"type": type(exc).__name__, "message": str(exc)}
    try:
        Provenance(commands=[{"argv": ["git"]}], timestamp="2026-01-01T00:00:00+00:00", dbs={}, git_head=None)
    except KernelError as exc:
        errors["non_receipt_command"] = {"type": type(exc).__name__, "message": str(exc)}

    try:
        Response(verb="x", payload={}, token_estimate=0, budget=1, truncated=False)  # type: ignore[call-arg]
        missing_provenance = {"raised": False}
    except TypeError as exc:
        missing_provenance = {"raised": True, "mentions_provenance": "provenance" in str(exc)}

    prov = Provenance(
        commands=[receipt],
        timestamp=inp["timestamp"],
        dbs={"atheneum": "/fixture/a.db"},
        git_head=inp["git_head"],
    )
    resp = Response(
        verb="demo",
        payload={"ok": True, "value": inp["value"]},
        provenance=prov,
        token_estimate=len(json.dumps({"ok": True, "value": inp["value"]})) // 4,
        budget=400,
        truncated=False,
    )
    return {
        "errors": errors,
        "missing_provenance": missing_provenance,
        "provenance": norm_value(prov.to_dict()),
        "response_dict": norm_value(resp.to_dict()),
    }


def case_context_graph_archive(inp, tmp: Path):
    from grounded_kernel.context_graph import ContextGraph, ThreadStatus

    db_path = tmp / inp["archive_db_name"]
    cg = ContextGraph(session_id=inp["session_id"])
    cg.set_root_invariants(inp["invariants"])
    thread = cg.open_thread(inp["thread_id"], inp["thread_title"], invariants=inp["thread_invariants"])
    for node in inp["nodes"]:
        cg.add_node(
            node_id=node["node_id"],
            kind=node["kind"],
            label=node["label"],
            payload=node["payload"],
            thread_id=inp["thread_id"],
        )
    edge = cg.add_edge(inp["edge"]["from"], inp["edge"]["to"], inp["edge"]["relation"], inp["edge"]["weight"])

    compiled_full = cg.compile_context(max_tokens=inp["full_max_tokens"])
    compiled_pruned = cg.compile_context(max_tokens=inp["pruned_max_tokens"])
    exported = cg.export_subthread(inp["thread_id"])
    summary_card = cg.close_thread(inp["thread_id"], inp["summary"], archive_db_path=str(db_path))
    active_after_close = cg.active_thread_id

    with contextlib.closing(sqlite3.connect(db_path)) as conn:
        threads_rows = conn.execute(
            "SELECT thread_id, session_id, title, status, summary, invariants, node_ids, created_at, closed_at "
            "FROM threads_archive"
        ).fetchall()
        node_rows = conn.execute(
            "SELECT node_id, thread_id, kind, label, payload, created_at "
            "FROM thread_nodes_archive ORDER BY node_id"
        ).fetchall()

    # Demand-page from a brand-new graph with nothing in memory.
    fresh = ContextGraph(session_id="fresh")
    recalled = fresh.recall_thread(inp["thread_id"], archive_db_path=str(db_path))
    fresh2 = ContextGraph(session_id="fresh2")
    inspected = fresh2.inspect_node(inp["nodes"][1]["node_id"], archive_db_path=str(db_path))

    # Archive a rejected subthread without contaminating in-memory nodes.
    rejected_data = json.loads(json.dumps(inp["rejected_subthread"]))
    cg.archive_rejected_subthread(rejected_data, inp["reject_reason"], archive_db_path=str(db_path))
    rejected_nodes_in_memory = [n["node_id"] for n in rejected_data["nodes"] if n["node_id"] in cg.nodes]
    with contextlib.closing(sqlite3.connect(db_path)) as conn:
        rejected_rows = conn.execute(
            "SELECT thread_id, status, summary FROM threads_archive WHERE thread_id = ?",
            (rejected_data["thread_id"],),
        ).fetchall()

    negative = {}
    for label, fn in (
        ("close_unknown", lambda: cg.close_thread("nope", "x")),
        ("recall_unknown", lambda: fresh.recall_thread("nope", archive_db_path=str(tmp / "none.db"))),
        ("inspect_unknown", lambda: fresh2.inspect_node("nope", archive_db_path=str(tmp / "none.db"))),
        ("duplicate_node", lambda: cg.add_node(inp["nodes"][0]["node_id"], kind="x", label="dup")),
        ("edge_missing_target", lambda: cg.add_edge(inp["nodes"][0]["node_id"], "missing", "verifies")),
    ):
        try:
            fn()
            negative[label] = "NO_ERROR"
        except ValueError as exc:
            negative[label] = norm_value(str(exc), str(tmp))

    return {
        "thread_status_before_close": ThreadStatus.OPEN.value,
        "thread_status_after_open": thread.status.value,
        "edge": dataclasses.asdict(edge),
        "compiled_full": norm_value(compiled_full),
        "compiled_pruned": norm_value(compiled_pruned),
        "exported": norm_value(exported),
        "summary_card": norm_value(summary_card),
        "active_after_close": active_after_close,
        "archive_exists": db_path.exists(),
        "threads_rows": norm_value([list(r) for r in threads_rows], str(tmp)),
        "node_rows": norm_value([list(r) for r in node_rows], str(tmp)),
        "recalled": {
            "thread_id": recalled.thread_id,
            "title": recalled.title,
            "status": recalled.status.value,
            "invariants": recalled.invariants,
            "node_ids": recalled.node_ids,
            "summary": recalled.summary,
            "closed_at": norm_value(recalled.closed_at),
            "created_at": norm_value(recalled.created_at),
        },
        "inspected": norm_value(inspected, str(tmp)),
        "rejected_nodes_in_memory": rejected_nodes_in_memory,
        "rejected_rows": [list(r) for r in rejected_rows],
        "negative": negative,
    }


def case_ledger_hash_contract(inp, tmp: Path):
    from grounded_kernel.ledger import _compute_entry_hash, _hash_receipt
    from grounded_kernel.receipts import CommandReceipt

    r = CommandReceipt(**{**inp["receipt"], "argv": tuple(inp["receipt"]["argv"])})
    sealed = r.seal()
    entry = dict(inp["fixed_entry"])
    fixed_hash = _compute_entry_hash(entry)
    entry_with_hash = dict(entry)
    entry_with_hash["entry_hash"] = fixed_hash
    return {
        "receipt_unsealed_hash": _hash_receipt(r),
        "receipt_dict_hash": _hash_receipt(r.to_dict()),
        "receipt_sealed_hash": _hash_receipt(sealed),
        "receipt_sealed_sha256": sealed.sha256,
        "fixed_entry_hash": fixed_hash,
        "entry_hash_ignores_payload_full_and_receipts": _compute_entry_hash(
            {**entry, "payload_full": {"ignored": True}, "receipts": [1, 2]}
        ) == fixed_hash,
        "entry_hash_ignores_entry_hash_field": _compute_entry_hash(entry_with_hash) == fixed_hash,
    }


def case_ledger_append_verify_journal(inp, tmp: Path):
    from grounded_kernel import connect
    from grounded_kernel.ledger import _compute_entry_hash
    from grounded_kernel.receipts import CommandReceipt

    k = connect(None, cwd=str(tmp), atheneum_db=str(tmp / "missing_atheneum.db"))
    det_receipt = CommandReceipt(
        argv=("probe", "one"),
        cwd="/fixture/cwd",
        returncode=0,
        stdout="ok",
        stderr="",
        started_at="2026-01-01T00:00:00+00:00",
        duration_ms=1,
    ).seal()

    append_payloads = []
    for idx, entry in enumerate(inp["entries"]):
        receipts = [det_receipt] if idx == 0 else []
        resp = k.ledger_append(
            session_id=inp["session_id"],
            kind=entry["kind"],
            verdict=entry["verdict"],
            payload=entry["payload"],
            receipts=receipts,
            budget=400,
        )
        append_payloads.append(norm_value(resp.payload, str(tmp)))

    journal_path = tmp / ".gkh" / "ledger" / f"{inp['session_id']}.jsonl"
    lines = [json.loads(line) for line in journal_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    chain = []
    prev_ok = True
    hash_ok = True
    previous_raw_hash = "0" * 64
    for raw in lines:
        stored = {k: v for k, v in raw.items() if k not in ("payload_full", "receipts")}
        if stored["prev_hash"] != previous_raw_hash:
            prev_ok = False
        if stored["entry_hash"] != _compute_entry_hash(stored):
            hash_ok = False
        previous_raw_hash = stored["entry_hash"]
        norm_stored = norm_value(stored, str(tmp))
        norm_stored["entry_hash"] = "<ENTRY_HASH>"
        norm_stored["prev_hash"] = "<ENTRY_HASH>"
        chain.append(norm_stored)

    receipt_store = tmp / ".gkh" / "ledger" / "receipts" / f"{det_receipt.sha256}.json"
    receipt_file_content = json.loads(receipt_store.read_text(encoding="utf-8")) if receipt_store.exists() else None

    verify_resp = k.ledger_verify(inp["session_id"], budget=400)

    # Tamper the stored payload of the last entry -> hash mismatch verdict.
    tampered_lines = [json.loads(line) for line in journal_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    tampered_lines[-1]["payload"] = {**tampered_lines[-1]["payload"], "injected": True}
    journal_path.write_text(
        "\n".join(json.dumps(x) for x in tampered_lines) + "\n", encoding="utf-8"
    )
    tamper_resp = k.ledger_verify(inp["session_id"], budget=400)

    return {
        "append_payloads": append_payloads,
        "journal_line_count": len(lines),
        "chain": chain,
        "chain_prev_links_valid": prev_ok,
        "chain_entry_hashes_valid": hash_ok,
        "receipt_store_file_exists": receipt_store.exists(),
        "receipt_store_sha256": receipt_file_content.get("sha256") if receipt_file_content else None,
        "verify": summarize_response(verify_resp, str(tmp)),
        "tamper_verify": summarize_response(tamper_resp, str(tmp)),
    }


def case_plugin_manifest_contract_actual(inp, tmp: Path):
    from grounded_kernel import connect
    from grounded_kernel.plugins import _PLUGIN_REGISTRY

    name = inp["plugin_name"]
    module = importlib.import_module(f"grounded_kernel.plugins.{name}")
    manifest = module.manifest()
    verbs = module.VERBS
    callables_ok = all(callable(getattr(module, verb, None)) for verb in verbs)
    registry_entry = _PLUGIN_REGISTRY[name]

    k = connect(None, cwd=str(tmp), atheneum_db=str(tmp / "missing_atheneum.db"))
    handle = k.plugin(name)
    at_rest = {
        "loaded": handle.loaded,
        "manifest": handle.manifest,
        "repr": repr(handle),
    }
    listing_before = k.plugins.listing()
    verbs_keys = sorted(handle.verbs.keys())
    after_load = {"loaded": handle.loaded, "quarantined": handle.quarantined, "repr": repr(handle)}

    task_resp = handle.tasks(status=inp["task_status"], budget=300)
    flat_owner = k.plugins.find_verb_owner("tasks")
    flat_available = "tasks" in k.plugins.all_verbs()

    return {
        "manifest": manifest,
        "module_verbs": verbs,
        "module_verbs_callable": callables_ok,
        "registry_purpose_matches": registry_entry["purpose"] == manifest["purpose"],
        "registry_verbs_match_module": registry_entry["verbs"] == verbs,
        "at_rest": norm_value(at_rest, str(tmp)),
        "listing_at_rest": norm_value(listing_before, str(tmp)),
        "verbs_keys_after_load": verbs_keys,
        "after_load": norm_value(after_load, str(tmp)),
        "flat_owner": flat_owner,
        "flat_available": flat_available,
        "tasks_response": summarize_response(task_resp, str(tmp)),
    }


def case_plugin_dynamic_lifecycle(inp, tmp: Path):
    from grounded_kernel import connect
    from grounded_kernel.errors import KernelError

    k = connect(None, cwd=str(tmp), atheneum_db=str(tmp / "missing_atheneum.db"))
    plugins_dir = tmp / "plugins"

    handle = k.plugins.register_code(
        inp["valid_name"], inp["valid_code"], purpose=inp["valid_purpose"], persist_dir=plugins_dir
    )
    persisted_path = plugins_dir / f"{inp['valid_name']}.py"
    ok_resp = handle.echo(inp["echo_text"])
    listing = k.plugins.listing()

    # Out-of-contract module is quarantined at registration and raises.
    contract_error = None
    try:
        k.plugins.register_code(
            inp["bad_contract_name"],
            inp["bad_contract_code"],
            purpose="bad contract",
            persist_dir=plugins_dir,
        )
    except KernelError as exc:
        contract_error = str(exc)
    bad_listing = k.plugins.listing()

    # Syntax error never writes a file or registers.
    syntax_error = None
    try:
        k.plugins.register_code(
            inp["syntax_name"], inp["syntax_error_code"], persist_dir=plugins_dir
        )
    except KernelError as exc:
        syntax_error = str(exc)
    syntax_file_exists = (plugins_dir / f"{inp['syntax_name']}.py").exists()

    # A verb that raises is quarantined on first invocation; later calls refuse.
    raising = k.plugins.register_code(
        inp["raising_name"], inp["raising_code"], purpose="raises", persist_dir=plugins_dir
    )
    first = raising.boom()
    second = raising.boom()
    raising_listing = k.plugins.listing()

    # Re-registering lifts quarantine with a fresh handle.
    k.plugins.register(inp["raising_name"], str(plugins_dir / f"{inp['raising_name']}.py"), "raises")
    relifted = k.plugins.plugin(inp["raising_name"])
    relifted_loaded_state = {"quarantined": relifted.quarantined, "loaded": relifted.loaded}
    relifted.verbs  # force load
    relifted_loaded_state = {"quarantined": relifted.quarantined, "loaded": relifted.loaded}

    return {
        "persisted_file_exists": persisted_path.exists(),
        "persisted_file_matches_input": persisted_path.read_text(encoding="utf-8") == inp["valid_code"],
        "echo_response": summarize_response(ok_resp, str(tmp)),
        "listing_after_valid": norm_value(listing, str(tmp)),
        "contract_error": norm_value(contract_error, str(tmp)),
        "bad_listing": norm_value(bad_listing, str(tmp)),
        "syntax_error": norm_value(syntax_error, str(tmp)),
        "syntax_file_exists": syntax_file_exists,
        "first_quarantine_response": summarize_response(first, str(tmp)),
        "second_quarantine_response": summarize_response(second, str(tmp)),
        "raising_listing": norm_value(raising_listing, str(tmp)),
        "relifted_state": relifted_loaded_state,
    }


def case_cli_parse_and_help(inp, tmp: Path):
    from grounded_kernel.cli import parse_args

    parsed = []
    for argv in inp["parse_argvs"]:
        ns = parse_args(argv)
        parsed.append({"argv": argv, "namespace": vars(ns)})

    env = os.environ.copy()
    env["PYTHONPATH"] = str(ORACLE_SRC)
    # Pin argparse wrapping/localization so help/error parsing is deterministic
    # across terminals and locales.
    env["COLUMNS"] = "80"
    env["LC_ALL"] = "C"

    help_proc = subprocess.run(
        [sys.executable, "-m", "grounded_kernel.cli", "--help"],
        capture_output=True,
        text=True,
        env=env,
        timeout=30,
    )
    help_lines = help_proc.stdout.splitlines()
    subcommands = []
    capture = False
    for line in help_lines:
        if line.strip().startswith("{"):
            subcommands = sorted(part.strip() for part in line.strip().strip("{}").split(",") if part.strip())
            break
    usage_line = help_lines[0] if help_lines else ""

    bad_proc = subprocess.run(
        [sys.executable, "-m", "grounded_kernel.cli", inp["invalid_command"]],
        capture_output=True,
        text=True,
        env=env,
        timeout=30,
    )
    run_missing = subprocess.run(
        [sys.executable, "-m", "grounded_kernel.cli", "run"],
        capture_output=True,
        text=True,
        env=env,
        timeout=30,
    )
    return {
        "parsed": parsed,
        "help": {
            "returncode": help_proc.returncode,
            "usage_line": norm_value(usage_line),
            "subcommands": subcommands,
            "has_description": "Grounded Kernel Harness (GKH)" in help_proc.stdout,
            "stderr": help_proc.stderr,
        },
        "invalid": {
            "returncode": bad_proc.returncode,
            "mentions_invalid_choice": "invalid choice" in bad_proc.stderr,
            "mentions_usage": "usage: gkh" in bad_proc.stderr,
        },
        "run_missing_required": {
            "returncode": run_missing.returncode,
            "mentions_task_required": "--task" in run_missing.stderr and "required" in run_missing.stderr,
        },
    }


def case_cli_status_report(inp, tmp: Path):
    from grounded_kernel.cli import main

    if inp.get("results_tsv"):
        (tmp / "results.tsv").write_text(inp["results_tsv"], encoding="utf-8")
    if inp.get("stop_file"):
        (tmp / ".stop_evolution").write_text("stop\n", encoding="utf-8")
    if inp.get("state_file"):
        (tmp / ".evolution_state.json").write_text("{}\n", encoding="utf-8")

    old_cwd = Path.cwd()
    buf = io.StringIO()
    try:
        os.chdir(tmp)
        with contextlib.redirect_stdout(buf):
            rc = main(["status"])
    finally:
        os.chdir(old_cwd)
    return {"returncode": rc, "stdout": norm_value(buf.getvalue(), str(tmp))}


def case_error_negative_verbs(inp, tmp: Path):
    from grounded_kernel import connect
    from grounded_kernel.errors import UnknownVerbError

    workspace = tmp / "ws"
    workspace.mkdir()
    outside = tmp / "outside.txt"
    k = connect(None, cwd=str(workspace), atheneum_db=str(workspace / "missing_atheneum.db"))

    unknown = {}
    try:
        getattr(k, inp["unknown_verb"])
    except UnknownVerbError as exc:
        msg = str(exc)
        unknown = {
            "error_type": type(exc).__name__,
            "mentions_suggestion": "Did you mean 'read'?" in msg,
            "mentions_unknown_name": repr(inp["unknown_verb"]) in msg,
            "valid_verbs_section_lines": len(msg.split("Valid verbs:")[-1].strip().splitlines()),
        }
    missing_plugin = {}
    try:
        k.plugins.plugin(inp["unknown_plugin"])
    except UnknownVerbError as exc:
        missing_plugin = {"error_type": type(exc).__name__, "message": str(exc)}

    read_missing = k.read("does-not-exist.txt")

    k.write(inp["write_file"], "alpha\nbeta\ngamma\n")
    placeholder_patch = k.patch("path", "a", "b")
    empty_patch = k.patch(inp["write_file"], "", "x")
    missing_patch = k.patch(inp["write_file"], "NOT IN FILE", "x")
    not_found_patch = k.patch("missing.txt", "a", "b")
    empty_edit = k.edit(inp["write_file"], "   ", "x")
    outside_write = k.write(str(outside), "should not exist")

    return {
        "unknown_verb": unknown,
        "missing_plugin": missing_plugin,
        "read_missing": summarize_response(read_missing, str(tmp)),
        "placeholder_patch": summarize_response(placeholder_patch, str(tmp)),
        "empty_patch": summarize_response(empty_patch, str(tmp)),
        "missing_patch": summarize_response(missing_patch, str(tmp)),
        "not_found_patch": summarize_response(not_found_patch, str(tmp)),
        "empty_edit": summarize_response(empty_edit, str(tmp)),
        "outside_write": summarize_response(outside_write, str(tmp)),
        "outside_file_created": outside.exists(),
    }


def case_llm_endpoint_config(inp, tmp: Path):
    from grounded_kernel.endpoint import Endpoint, Router, RouteError
    from grounded_kernel.llm import (
        complete,
        is_local_endpoint,
        probe_server_context_window,
        probe_tool_calling_capability,
        resolve_llm_config,
    )

    keys = [
        "GKH_LLM_BASE_URL", "GKH_LLM_API_KEY", "GKH_LLM_MODEL",
        "GKH_LLM_MUTATOR_BASE_URL", "GKH_LLM_MUTATOR_API_KEY", "GKH_LLM_MUTATOR_MODEL",
        "GKH_LLM_TEMPERATURE", "GKH_LLM_MUTATOR_TEMPERATURE",
        "GKH_TOOL_CALLING", "GKH_SERVER_N_CTX", "STRIX_NPU_BASE_URL",
    ]
    saved = {key: os.environ.get(key) for key in keys}
    try:
        for key in keys:
            os.environ.pop(key, None)

        # Missing requirements -> exact honest error, no network attempt.
        complete_missing = complete([{"role": "user", "content": "ping"}])

        os.environ.update({
            "GKH_LLM_BASE_URL": inp["global"]["base_url"],
            "GKH_LLM_API_KEY": inp["global"]["api_key"],
            "GKH_LLM_MODEL": inp["global"]["model"],
            "GKH_LLM_MUTATOR_BASE_URL": inp["mutator"]["base_url"],
            "GKH_LLM_MUTATOR_API_KEY": inp["mutator"]["api_key"],
            "GKH_LLM_MUTATOR_MODEL": inp["mutator"]["model"],
        })
        resolution = {
            "global": list(resolve_llm_config()),
            "phase_mutator": list(resolve_llm_config(phase="mutator")),
            "phase_unknown_falls_back": list(resolve_llm_config(phase="reviewer")),
            "explicit_overrides_phase": list(resolve_llm_config(
                phase="mutator", base_url="http://explicit/v1", api_key="explicit-key", model="explicit-model"
            )),
        }

        local_checks = {url: is_local_endpoint(url) for url in inp["local_endpoint_urls"]}

        os.environ["GKH_SERVER_N_CTX"] = str(inp["server_n_ctx"])
        n_ctx = probe_server_context_window("http://192.0.2.1/v1")
        os.environ.pop("GKH_SERVER_N_CTX", None)

        os.environ["GKH_TOOL_CALLING"] = "off"
        tc_off = probe_tool_calling_capability(base_url="http://192.0.2.1/v1", model="m")
        os.environ["GKH_TOOL_CALLING"] = "on"
        tc_on = probe_tool_calling_capability(base_url="http://192.0.2.1/v1", model="m")

        ep = Endpoint(inp["endpoint"]["base_url"], "fixture", inp["endpoint"]["route"])
        invalid_route = None
        try:
            Endpoint("http://x", "bad", "tpu")
        except ValueError as exc:
            invalid_route = str(exc)
        ep_root = ep.root_url

        # Router with no env endpoints raises a RouteError carrying reasons.
        for key in ("GKH_LLM_BASE_URL", "STRIX_NPU_BASE_URL"):
            os.environ.pop(key, None)
        router = Router.from_env()
        route_error = None
        try:
            router.pick("auto")
        except RouteError as exc:
            route_error = {"message": str(exc), "reasons": exc.reasons}
        route_pref_error = None
        try:
            router.pick("tpu")
        except ValueError as exc:
            route_pref_error = str(exc)

        return {
            "complete_missing": {
                "content": complete_missing[0],
                "err": complete_missing[1],
                "usage": complete_missing[2],
            },
            "resolution": resolution,
            "local_checks": local_checks,
            "probed_n_ctx": n_ctx,
            "tool_calling": {"off": tc_off, "on": tc_on},
            "endpoint_root_url": ep_root,
            "invalid_route": invalid_route,
            "router_env_endpoint_count": len(router.endpoints),
            "route_error": route_error,
            "route_pref_error": route_pref_error,
        }
    finally:
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def case_compaction_ccr(inp, tmp: Path):
    from grounded_kernel.compaction import (
        CCRIntegrityError,
        CCRStore,
        CompactionEngine,
        build_compaction_engine,
        estimate_tokens,
    )

    store = CCRStore(tmp / ".gkh" / "cache" / "ccr")
    engine = CompactionEngine(store=store, threshold_tokens=inp["threshold_tokens"])
    pruned = engine.prune_observation(inp["text"])
    receipt = store.put(inp["text"])
    got = store.get(receipt.sha256)
    sliced = store.slice(receipt.sha256, inp["slice"]["start"], inp["slice"]["end"])

    # Corrupt the cached file in place -> integrity check must refuse it.
    cache_file = tmp / ".gkh" / "cache" / "ccr" / f"{receipt.sha256}.txt"
    cache_file.write_text("corrupted", encoding="utf-8")
    integrity_error = None
    try:
        store.get(receipt.sha256)
    except CCRIntegrityError as exc:
        integrity_error = norm_value(str(exc), str(tmp))

    messages = json.loads(json.dumps(inp["messages"]))
    messages_before = json.loads(json.dumps(inp["messages"]))
    engine2 = CompactionEngine(store=store, threshold_tokens=inp["threshold_tokens"], emergency_threshold_tokens=40)
    compacted = engine2.compact_messages(messages, emergency=True, target_tokens=inp["target_tokens"])

    os.environ["GKH_PRUNE_TOKENS"] = "off"
    try:
        disabled = build_compaction_engine(tmp)
    finally:
        os.environ.pop("GKH_PRUNE_TOKENS", None)
    os.environ["GKH_PRUNE_TOKENS"] = str(inp["threshold_tokens"])
    try:
        built = build_compaction_engine(tmp)
    finally:
        os.environ.pop("GKH_PRUNE_TOKENS", None)

    return {
        "estimate_tokens": estimate_tokens(inp["text"]),
        "pruned": norm_value(pruned, str(tmp)),
        "receipt": {
            "sha256": receipt.sha256,
            "lines": receipt.lines,
            "bytes": receipt.bytes,
            "path": norm_value(str(receipt.path), str(tmp)),
        },
        "roundtrip_equal": got == inp["text"],
        "sliced": sliced,
        "integrity_error": integrity_error,
        "compacted": {
            "tokens_before": compacted.tokens_before,
            "tokens_after": compacted.tokens_after,
            "dropped_groups": compacted.dropped_groups,
            "dropped_messages": compacted.dropped_messages,
            "ccr_sha256": compacted.ccr_sha256,
            "messages": norm_value(compacted.messages, str(tmp)),
            "input_not_mutated": messages == messages_before,
        },
        "events": norm_value(engine.events, str(tmp)),
        "prune_disabled_returns_none": disabled is None,
        "built_threshold": built.threshold_tokens if built else None,
    }


def case_kernel_file_verbs(inp, tmp: Path):
    from grounded_kernel import connect

    ws = tmp / "ws"
    ws.mkdir()
    k = connect(None, cwd=str(ws), atheneum_db=str(ws / "missing_atheneum.db"))

    write1 = k.write(inp["file"], inp["initial_content"])
    read1 = k.read(inp["file"])
    patch1 = k.patch(inp["file"], inp["patch_target"], inp["patch_replacement"])
    read2 = k.read(inp["file"])
    edit1 = k.edit(inp["file"], inp["edit_search"], inp["edit_replace"])
    read3 = k.read(inp["file"])
    write_no_overwrite = k.write(inp["file"], "nope", overwrite=False)
    search = k.search(inp["search_pattern"], path=inp["search_path"], include_tests=True)
    exec_resp = k.exec(inp["exec_cmd"])
    final_content = (ws / inp["file"]).read_text(encoding="utf-8")

    return {
        "write": summarize_response(write1, str(tmp)),
        "read": summarize_response(read1, str(tmp)),
        "patch": summarize_response(patch1, str(tmp)),
        "read_after_patch": summarize_response(read2, str(tmp)),
        "edit": summarize_response(edit1, str(tmp)),
        "read_after_edit": summarize_response(read3, str(tmp)),
        "write_no_overwrite": summarize_response(write_no_overwrite, str(tmp)),
        "search": summarize_response(search, str(tmp)),
        "exec": summarize_response(exec_resp, str(tmp)),
        "final_content": final_content,
    }


CASES = {
    "receipt_seal_deterministic": case_receipt_seal_deterministic,
    "receipt_run_command_success": case_receipt_run_command_success,
    "receipt_run_command_stdin": case_receipt_run_command_stdin,
    "receipt_run_command_failure": case_receipt_run_command_failure,
    "receipt_run_command_missing_executable": case_receipt_run_command_missing_executable,
    "receipt_run_command_timeout": case_receipt_run_command_timeout,
    "response_envelope_budget": case_response_envelope_budget,
    "response_provenance_contract": case_response_provenance_contract,
    "context_graph_archive": case_context_graph_archive,
    "ledger_hash_contract": case_ledger_hash_contract,
    "ledger_append_verify_journal": case_ledger_append_verify_journal,
    "plugin_manifest_contract_actual": case_plugin_manifest_contract_actual,
    "plugin_dynamic_lifecycle": case_plugin_dynamic_lifecycle,
    "cli_parse_and_help": case_cli_parse_and_help,
    "cli_status_report": case_cli_status_report,
    "error_negative_verbs": case_error_negative_verbs,
    "llm_endpoint_config": case_llm_endpoint_config,
    "compaction_ccr": case_compaction_ccr,
    "kernel_file_verbs": case_kernel_file_verbs,
}


def run_case(case: dict):
    case_id = case["id"]
    handler = CASES.get(case_id)
    if handler is None:
        return None, f"no handler registered for case id {case_id!r}"
    with tempfile.TemporaryDirectory(prefix="gkh-conformance-") as td:
        tmp = Path(td)
        # Isolate git discovery so an ambient parent repository can never make
        # Kernel._git_head or `gkh status` depend on the host checkout.
        old_ceiling = os.environ.get("GIT_CEILING_DIRECTORIES")
        os.environ["GIT_CEILING_DIRECTORIES"] = str(tmp)
        try:
            actual = handler(case["input"], tmp)
            return actual, None
        except Exception as exc:  # pragma: no cover - surfaced honestly as failure
            import traceback
            return None, f"{type(exc).__name__}: {exc}\n{traceback.format_exc()}"
        finally:
            if old_ceiling is None:
                os.environ.pop("GIT_CEILING_DIRECTORIES", None)
            else:
                os.environ["GIT_CEILING_DIRECTORIES"] = old_ceiling


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Run GKH Python oracle conformance cases")
    parser.add_argument("--regenerate", action="store_true", help="Recapture expected values from the oracle")
    parser.add_argument("--filter", default=None, help="Only run cases matching this substring")
    parser.add_argument("--json-out", default=None, help="Write machine-readable summary JSON to this path")
    args = parser.parse_args(argv)

    case_files = sorted(CASES_DIR.glob("*.json"))
    if not case_files:
        print(f"no fixture files under {CASES_DIR}", file=sys.stderr)
        return 2

    results = []
    passed = failed = skipped = 0
    for path in case_files:
        case = json.loads(path.read_text(encoding="utf-8"))
        if args.filter and args.filter not in case["id"] and args.filter not in case.get("category", ""):
            continue
        if case.get("skip"):
            skipped += 1
            results.append({
                "id": case["id"], "category": case.get("category"), "status": "SKIP",
                "reason": case["skip"],
            })
            print(f"SKIP {case['id']}: {case['skip']}")
            continue
        actual, error = run_case(case)
        if error is not None:
            failed += 1
            results.append({
                "id": case["id"], "category": case.get("category"), "status": "ERROR",
                "error": error,
            })
            print(f"FAIL {case['id']} [{case.get('category')}]: execution error\n{error}")
            continue
        if args.regenerate:
            case["expected"] = actual
            path.write_text(json.dumps(case, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
            results.append({
                "id": case["id"], "category": case.get("category"), "status": "REGENERATED",
            })
            print(f"REGENERATED {case['id']} [{case.get('category')}]")
            continue
        expected = case.get("expected")
        if expected == actual:
            passed += 1
            results.append({
                "id": case["id"], "category": case.get("category"), "status": "PASS",
            })
            print(f"PASS {case['id']} [{case.get('category')}]")
        else:
            failed += 1
            results.append({
                "id": case["id"], "category": case.get("category"), "status": "FAIL",
                "expected": expected, "actual": actual,
            })
            print(f"FAIL {case['id']} [{case.get('category')}]")
            exp_lines = json.dumps(expected, indent=2, sort_keys=True, ensure_ascii=False).splitlines()
            act_lines = json.dumps(actual, indent=2, sort_keys=True, ensure_ascii=False).splitlines()
            shown = 0
            for i in range(max(len(exp_lines), len(act_lines))):
                e = exp_lines[i] if i < len(exp_lines) else "<missing>"
                a = act_lines[i] if i < len(act_lines) else "<missing>"
                if e != a:
                    print(f"  first diff at normalized line {i + 1}:")
                    print(f"    expected: {e}")
                    print(f"    actual:   {a}")
                    shown += 1
                    if shown >= 5:
                        break

    if args.regenerate:
        print(f"Regenerated {len(results)} case(s); run without --regenerate to verify.")
        return 0
    summary = {
        "oracle_python": sys.version,
        "oracle_version": importlib.import_module("grounded_kernel").__version__,
        "total": len(results),
        "passed": passed,
        "failed": failed,
        "skipped": skipped,
        "results": results,
    }
    print(f"SUMMARY total={len(results)} passed={passed} failed={failed} skipped={skipped}")
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
