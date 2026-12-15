#!/usr/bin/env python3
"""Phase 2 parity oracle runner.

Executes a `gkh-scenario/1.0` scenario JSON using the real Python oracle in
`grounded-kernel/src/grounded_kernel/` and emits a raw `gkh-result/1.0` JSON
result. Must be run with `grounded-kernel/.venv/bin/python`.

CLI:
  oracle_runner.py --input <scenario.json> --output <result.json | ->
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import posixpath
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
SCHEMA_DIR = REPO_ROOT / "phase2" / "schemas"
ORACLE_SRC = REPO_ROOT / "grounded-kernel" / "src"

# Make sibling stdlib helper importable regardless of cwd.
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))
import schema_check  # noqa: E402


class HarnessError(Exception):
    """Scenario/schema/fixture/harness error -> exit 2."""


# ---------------------------------------------------------------------------
# Independent canonical JSON + seal hash (mirrors PARITY_CONTRACT §2.1/§8.1)
# ---------------------------------------------------------------------------

def canonical_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def recompute_receipt_seal(receipt: Dict[str, Any]) -> str:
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
    return hashlib.sha256(canonical_json(body).encode("utf-8")).hexdigest()


def receipt_hash_validity(receipt: Any) -> Optional[bool]:
    if hasattr(receipt, "to_dict"):
        d = receipt.to_dict()
    else:
        d = dict(receipt)
    if not d.get("sha256"):
        return None
    return recompute_receipt_seal(d) == d.get("sha256")


# ---------------------------------------------------------------------------
# Session env (§3.2) and fixture setup (§3.3)
# ---------------------------------------------------------------------------

SCRUB_PREFIXES = ("GKH_", "GIT_", "PYTHON", "ATHENEUM", "MAGALLAN")
SCRUB_EXACT = {"VIRTUAL_ENV", "CONDA_PREFIX", "OLDPWD"}


def build_session_env(tmp_root: str, session_id: str) -> Dict[str, str]:
    parent = dict(os.environ)
    scrubbed: Dict[str, str] = {}
    for key, value in parent.items():
        if key in SCRUB_EXACT:
            continue
        if any(key.startswith(prefix) for prefix in SCRUB_PREFIXES):
            continue
        scrubbed[key] = value
    inherited_path = scrubbed.get("PATH", "/usr/bin:/bin")
    scrubbed.update(
        {
            "HOME": str(Path(tmp_root) / "home"),
            "TMPDIR": str(Path(tmp_root) / "tmp"),
            "PATH": str(Path(tmp_root) / "bin") + ":" + inherited_path,
            "GIT_CEILING_DIRECTORIES": tmp_root,
            "GIT_CONFIG_NOSYSTEM": "1",
            "LC_ALL": "C",
            "LANG": "C",
            "TZ": "UTC",
            "COLUMNS": "80",
            "GKH_SESSION_ID": session_id,
            "PYTHONDONTWRITEBYTECODE": "1",
            "PYTHONHASHSEED": "0",
        }
    )
    return scrubbed


def _write_text(path: Path, content: str, mode: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    os.chmod(path, mode)


def _write_bytes(path: Path, data: bytes, mode: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    os.chmod(path, mode)


def _fixture_command(argv: List[str], cwd: Path, env: Dict[str, str]) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        argv,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        errors="replace",
    )
    return proc


def setup_fixture(scenario: dict, tmp_root: Path, workspace: Path, session_env: Dict[str, str]) -> None:
    fixture = scenario.get("fixture") or {}
    home = tmp_root / "home"
    tmpdir = tmp_root / "tmp"
    bindir = tmp_root / "bin"
    for d in (home, tmpdir, bindir, workspace):
        d.mkdir(parents=True, exist_ok=True)

    # 1. Workspace files/executables/binary/dirs
    for rel, content in (fixture.get("workspace_files") or {}).items():
        _write_text(workspace / rel, content, 0o644)
    for rel, content in (fixture.get("workspace_executables") or {}).items():
        _write_text(workspace / rel, content, 0o755)
    for rel, hex_text in (fixture.get("workspace_binary_hex") or {}).items():
        _write_bytes(workspace / rel, bytes.fromhex(hex_text), 0o644)
    for rel in fixture.get("workspace_dirs") or []:
        (workspace / rel).mkdir(parents=True, exist_ok=True)

    # 2. Home/bin/temp files
    for rel, content in (fixture.get("home_files") or {}).items():
        _write_text(home / rel, content, 0o644)
    for rel, content in (fixture.get("bin_files") or {}).items():
        _write_text(bindir / rel, content, 0o755)
    for rel, content in (fixture.get("temp_files") or {}).items():
        _write_text(tmp_root / rel, content, 0o644)

    # 3. Symlinks (link path under workspace; raw target string)
    for rel, target in (fixture.get("symlinks") or {}).items():
        link_path = workspace / rel
        link_path.parent.mkdir(parents=True, exist_ok=True)
        os.symlink(target, link_path)

    # 4. Deterministic git fixture
    git = fixture.get("git")
    if git is not None and git.get("init", True) is not False:
        branch = git.get("branch", "main")
        commit_message = git.get("commit_message", "initial fixture")
        user_name = git.get("user_name", "GKH Parity")
        user_email = git.get("user_email", "parity@example.invalid")
        author_date = git.get("author_date", "2026-01-01T00:00:00+00:00")
        committer_date = git.get("committer_date", "2026-01-01T00:00:00+00:00")
        git_env = dict(session_env)
        git_env.update(
            {
                "GIT_AUTHOR_NAME": user_name,
                "GIT_AUTHOR_EMAIL": user_email,
                "GIT_COMMITTER_NAME": user_name,
                "GIT_COMMITTER_EMAIL": user_email,
                "GIT_AUTHOR_DATE": author_date,
                "GIT_COMMITTER_DATE": committer_date,
            }
        )
        proc = _fixture_command(["git", "init", "-b", branch], workspace, git_env)
        if proc.returncode != 0:
            proc2 = _fixture_command(["git", "init"], workspace, git_env)
            if proc2.returncode != 0:
                raise HarnessError(f"git init failed: {proc2.stderr}")
            proc3 = _fixture_command(["git", "checkout", "-b", branch], workspace, git_env)
            if proc3.returncode != 0:
                raise HarnessError(f"git checkout -b failed: {proc3.stderr}")
        for argv in (
            ["git", "add", "-A"],
            ["git", "commit", "-m", commit_message],
        ):
            proc = _fixture_command(argv, workspace, git_env)
            if proc.returncode != 0:
                raise HarnessError(
                    f"fixture command {argv!r} failed rc={proc.returncode}: "
                    f"{proc.stderr.strip()}"
                )


# ---------------------------------------------------------------------------
# Receipt / projection helpers
# ---------------------------------------------------------------------------

def receipt_input_to_dataclass(entry: dict, receipts_module):
    return receipts_module.CommandReceipt(
        argv=tuple(entry["argv"]),
        cwd=entry["cwd"],
        returncode=entry["returncode"],
        stdout=entry["stdout"],
        stderr=entry["stderr"],
        started_at=entry["started_at"],
        duration_ms=entry["duration_ms"],
        timed_out=entry.get("timed_out", False),
        stdin=entry.get("stdin", ""),
        sha256=entry.get("sha256", ""),
        prev_sha256=entry.get("prev_sha256", ""),
    )


def project_node(node: Any) -> dict:
    return {
        "node_id": node.node_id,
        "kind": node.kind,
        "label": node.label,
        "payload": node.payload,
        "thread_id": node.thread_id,
        "created_at": node.created_at,
    }


def project_thread(thread: Any) -> dict:
    return {
        "thread_id": thread.thread_id,
        "title": thread.title,
        "status": thread.status.value,
        "invariants": thread.invariants,
        "node_ids": thread.node_ids,
        "summary": thread.summary,
        "created_at": thread.created_at,
        "closed_at": thread.closed_at,
    }


def project_edge(edge: Any) -> dict:
    return {
        "from_node": edge.from_node,
        "to_node": edge.to_node,
        "relation": edge.relation,
        "weight": edge.weight,
    }


def resolve_ws_path(workspace: str, value: Optional[str]) -> Optional[str]:
    if value is None:
        return None
    p = Path(value)
    if not p.is_absolute():
        p = Path(workspace) / p
    return str(p.resolve(strict=False))


def resolve_run_cwd(workspace: str, raw: Optional[str]) -> str:
    if raw is None:
        return workspace
    p = Path(raw)
    if not p.is_absolute():
        p = Path(workspace) / p
    resolved = p.resolve(strict=False)
    ws_resolved = Path(workspace).resolve()
    try:
        resolved.relative_to(ws_resolved)
    except ValueError as exc:
        raise HarnessError(
            f"receipt_run cwd resolves outside workspace: {raw!r} -> {resolved}"
        ) from exc
    return str(resolved)


def response_result(op_id: Any, op_name: str, resp: Any) -> dict:
    raw = resp.to_dict()
    validity = [receipt_hash_validity(c) for c in resp.provenance.commands]
    return {
        "id": op_id,
        "op": op_name,
        "status": "ok",
        "response": raw,
        "response_ok": resp.ok,
        "response_repr": repr(resp),
        "response_str": str(resp),
        "receipt_hash_validity": validity,
    }


def value_result(op_id: Any, op_name: str, value: Any) -> dict:
    return {"id": op_id, "op": op_name, "status": "ok", "value": value}


# ---------------------------------------------------------------------------
# Operation dispatch (§4)
# ---------------------------------------------------------------------------

class Dispatcher:
    def __init__(self, kernel: Any, workspace: str, modules: dict):
        self.k = kernel
        self.workspace = workspace
        self.modules = modules

    def _archive_arg(self, args: dict, key: str) -> Optional[str]:
        if key in args:
            return resolve_ws_path(self.workspace, args[key])
        return None

    def dispatch(self, op: dict) -> dict:
        op_id = op.get("id")
        op_name = op["op"]
        args = op.get("args")
        if args is None:
            args = {}
        handler = getattr(self, "_op_" + op_name, None)
        if handler is None:
            raise HarnessError(f"unknown operation {op_name!r}")
        try:
            kind, value = handler(args)
        except Exception as exc:  # per-op error result; scenario continues
            return {
                "id": op_id,
                "op": op_name,
                "status": "error",
                "error_type": type(exc).__name__,
                "error_message": str(exc),
            }
        if kind == "response":
            return response_result(op_id, op_name, value)
        return value_result(op_id, op_name, value)

    # -- ContextGraph direct API -------------------------------------------
    def _op_context_set_root_invariants(self, args):
        self.k.context_graph.set_root_invariants(args["invariants"])
        return "value", None

    def _op_context_open_thread(self, args):
        thread = self.k.context_graph.open_thread(
            args["thread_id"], args["title"], args.get("invariants")
        )
        return "value", project_thread(thread)

    def _op_context_add_node(self, args):
        node = self.k.context_graph.add_node(
            args["node_id"],
            args["kind"],
            args["label"],
            payload=args.get("payload"),
            thread_id=args.get("thread_id"),
        )
        return "value", project_node(node)

    def _op_context_add_edge(self, args):
        edge = self.k.context_graph.add_edge(
            args["from_node"],
            args["to_node"],
            args["relation"],
            weight=args.get("weight", 1.0),
        )
        return "value", project_edge(edge)

    def _op_context_inspect_node(self, args):
        value = self.k.context_graph.inspect_node(
            args["node_id"], archive_db_path=self._archive_arg(args, "archive_db")
        )
        return "value", value

    def _op_context_compile(self, args):
        value = self.k.context_graph.compile_context(
            max_tokens=args.get("max_tokens", 4096)
        )
        return "value", value

    def _op_context_close_thread(self, args):
        value = self.k.context_graph.close_thread(
            args["thread_id"],
            args["summary"],
            archive_db_path=self._archive_arg(args, "archive_db"),
        )
        return "value", value

    def _op_context_recall_thread(self, args):
        thread = self.k.context_graph.recall_thread(
            args["thread_id"], archive_db_path=self._archive_arg(args, "archive_db")
        )
        return "value", project_thread(thread)

    def _op_context_export_subthread(self, args):
        return "value", self.k.context_graph.export_subthread(args["thread_id"])

    def _op_context_merge_subthread(self, args):
        thread = self.k.context_graph.merge_subthread(
            args["subthread"], parent_thread_id=args.get("parent_thread_id")
        )
        return "value", project_thread(thread)

    def _op_context_archive_rejected(self, args):
        self.k.context_graph.archive_rejected_subthread(
            args["subthread"],
            args["reason"],
            archive_db_path=self._archive_arg(args, "archive_db"),
        )
        return "value", None

    # -- Kernel verbs (Response-returning) ---------------------------------
    def _op_verb_status(self, args):
        return "response", self.k.status(budget=args.get("budget", 400))

    def _op_verb_read(self, args):
        kwargs = {}
        for key in ("start", "end", "start_line", "end_line"):
            if key in args:
                kwargs[key] = args[key]
        return "response", self.k.read(
            args["path"], budget=args.get("budget", 1200), **kwargs
        )

    def _op_verb_write(self, args):
        return "response", self.k.write(
            args["path"],
            args["content"],
            overwrite=args.get("overwrite", True),
            budget=args.get("budget", 400),
        )

    def _op_verb_patch(self, args):
        return "response", self.k.patch(
            args["path"],
            args["target"],
            args["replacement"],
            budget=args.get("budget", 400),
        )

    def _op_verb_edit(self, args):
        return "response", self.k.edit(
            args["path"],
            search=args.get("search", ""),
            replace=args.get("replace", ""),
            target=args.get("target", ""),
            replacement=args.get("replacement", ""),
            budget=args.get("budget", 400),
        )

    def _op_verb_exec(self, args):
        return "response", self.k.exec(
            args["cmd"],
            timeout=args.get("timeout", 30),
            budget=args.get("budget", 400),
        )

    def _op_verb_search(self, args):
        return "response", self.k.search(
            args["pattern"],
            path=args.get("path", "."),
            include_tests=args.get("include_tests", False),
            context_lines=args.get("context_lines", 0),
            budget=args.get("budget", 1000),
        )

    def _op_verb_audit_deliverables(self, args):
        return "response", self.k.audit_deliverables(
            args["path"],
            claims=args.get("claims"),
            budget=args.get("budget", 1200),
            scan_scope=args.get("scan_scope", "diff"),
        )

    def _op_verb_open_thread(self, args):
        return "response", self.k.open_thread(
            args["thread_id"],
            args["title"],
            invariants=args.get("invariants"),
            budget=args.get("budget", 400),
        )

    def _op_verb_close_thread(self, args):
        return "response", self.k.close_thread(
            args["thread_id"],
            args["summary"],
            archive_db_path=self._archive_arg(args, "archive_db_path"),
            budget=args.get("budget", 400),
        )

    def _op_verb_recall_thread(self, args):
        return "response", self.k.recall_thread(
            args["thread_id"],
            archive_db_path=self._archive_arg(args, "archive_db_path"),
            budget=args.get("budget", 400),
        )

    def _op_verb_inspect_node(self, args):
        return "response", self.k.inspect_node(
            args["node_id"],
            archive_db_path=self._archive_arg(args, "archive_db_path"),
            budget=args.get("budget", 400),
        )

    def _op_verb_compile_context(self, args):
        return "response", self.k.compile_context(
            max_tokens=args.get("max_tokens", 4096),
            budget=args.get("budget", 400),
        )

    def _op_verb_list_plugins(self, args):
        return "response", self.k.list_plugins(budget=args.get("budget", 400))

    def _op_plugin_manifest(self, args):
        plugin = args["plugin"]
        handle = self.k.plugins.plugin(plugin)
        verbs = handle.verbs  # forces _load, may quarantine
        value = {
            "name": plugin,
            "registry_purpose": self.k.plugins._registry[plugin]["purpose"],
            "registry_verbs": self.k.plugins._registry[plugin]["verbs"],
            "manifest": handle.manifest,
            "verbs": handle.verbs,
            "loaded": handle.loaded,
            "quarantined": handle.quarantined,
            "quarantine_reason": handle.quarantine_reason,
            "repr": repr(handle),
        }
        return "value", value

    def _op_plugin_invoke(self, args):
        plugin = args["plugin"]
        verb = args["verb"]
        call_args = dict(args.get("args") or {})
        budget = args.get("budget", 400)
        handle = getattr(self.k.plugins, plugin)
        fn = getattr(handle, verb)
        resp = fn(**call_args, budget=budget)
        return "response", resp

    # -- Response / receipt utilities --------------------------------------
    def _op_response_make(self, args):
        receipts_mod = self.modules["receipts"]
        responses_mod = self.modules["responses"]
        receipts = [
            receipt_input_to_dataclass(r, receipts_mod)
            for r in args.get("receipts", [])
        ]
        dbs = args["dbs"] if "dbs" in args else self.k._dbs()
        git_head = args["git_head"] if "git_head" in args else self.k._git_head
        resp = responses_mod.make_response(
            args["verb"],
            args["payload"],
            receipts,
            dbs,
            git_head,
            args["budget"],
        )
        return "response", resp

    def _op_provenance_create(self, args):
        receipts_mod = self.modules["receipts"]
        responses_mod = self.modules["responses"]
        required = (
            "argv",
            "cwd",
            "returncode",
            "stdout",
            "stderr",
            "started_at",
            "duration_ms",
        )
        commands = []
        for item in args["commands"]:
            if isinstance(item, dict) and all(key in item for key in required):
                commands.append(receipt_input_to_dataclass(item, receipts_mod))
            else:
                commands.append(item)
        prov = responses_mod.Provenance(
            commands, args["timestamp"], args["dbs"], args["git_head"]
        )
        return "value", prov.to_dict()

    def _op_receipt_seal(self, args):
        receipts_mod = self.modules["receipts"]
        before = receipt_input_to_dataclass(args["receipt"], receipts_mod)
        prev = args.get("prev_sha256", "")
        sealed = before.seal(prev)
        sealed_dict = sealed.to_dict()
        recomputed = recompute_receipt_seal(sealed_dict)
        again = before.seal(prev).to_dict()
        uniq = before.seal("").sha256 != sealed.sha256
        value = {
            "unsealed": before.to_dict(),
            "sealed": sealed_dict,
            "hash_valid": recomputed == sealed_dict["sha256"],
            "deterministic": again == sealed_dict,
            "prev_chain_changes_hash": uniq,
        }
        return "value", value

    def _op_receipt_run(self, args):
        receipts_mod = self.modules["receipts"]
        cwd = resolve_run_cwd(self.workspace, args.get("cwd"))
        timeout = args.get("timeout", 30)
        input_text = args.get("input_text")
        env = args["env"] if "env" in args else None
        receipt = receipts_mod.run_command(
            args["argv"], cwd=cwd, timeout=timeout, env=env, input_text=input_text
        )
        rdict = receipt.to_dict()
        hash_valid = bool(rdict["sha256"]) and (
            recompute_receipt_seal(rdict) == rdict["sha256"]
        )
        value = {
            "receipt": rdict,
            "hash_sealed": bool(rdict["sha256"]),
            "hash_valid": hash_valid,
        }
        return "value", value

    # -- Ledger operations --------------------------------------------------
    def _op_ledger_hash_receipt(self, args):
        ledger_mod = self.modules["ledger"]
        return "value", ledger_mod._hash_receipt(args["receipt"])

    def _op_ledger_hash_entry(self, args):
        ledger_mod = self.modules["ledger"]
        return "value", ledger_mod._compute_entry_hash(args["entry"])

    def _op_ledger_append(self, args):
        resp = self.k.ledger_append(
            args["session_id"],
            args["kind"],
            args.get("verdict"),
            args["payload"],
            receipts=args.get("receipts", []),
            budget=args.get("budget", 400),
        )
        return "response", resp

    def _op_ledger_verify(self, args):
        resp = self.k.ledger_verify(
            args["session_id"], budget=args.get("budget", 400)
        )
        return "response", resp


# ---------------------------------------------------------------------------
# Snapshot (§6)
# ---------------------------------------------------------------------------

def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def snapshot_workspace_files(workspace: Path) -> Dict[str, Any]:
    out: List[Tuple[str, Any]] = []

    def walk(directory: Path, rel_prefix: str) -> None:
        try:
            entries = sorted(os.scandir(directory), key=lambda e: e.name)
        except OSError:
            return
        for entry in entries:
            rel = entry.name if not rel_prefix else posixpath.join(rel_prefix, entry.name)
            if entry.is_symlink():
                out.append((rel, {"symlink": os.readlink(entry.path)}))
            elif entry.is_dir(follow_symlinks=False):
                if rel in (".git", ".gkh"):
                    continue
                walk(Path(entry.path), rel)
            elif entry.is_file(follow_symlinks=False):
                p = Path(entry.path)
                out.append((rel, {"bytes": p.stat().st_size, "sha256": sha256_file(p)}))

    walk(workspace, "")
    out.sort(key=lambda item: item[0])
    return {k: v for k, v in out}


def snapshot_sqlite_archives(workspace: Path) -> Dict[str, Any]:
    gkh_dir = workspace / ".gkh"
    files: List[Path] = []
    if gkh_dir.is_dir():
        for dirpath, dirnames, filenames in os.walk(gkh_dir, followlinks=False):
            dirnames.sort()
            for name in sorted(filenames):
                p = Path(dirpath) / name
                if p.name.endswith(".db") and p.is_file() and not p.is_symlink():
                    files.append(p)
    files.sort(key=lambda p: str(p.relative_to(workspace)).replace(os.sep, "/"))
    result: Dict[str, Any] = {}
    for db_path in files:
        rel = str(db_path.relative_to(workspace)).replace(os.sep, "/")
        uri = "file:" + str(db_path) + "?mode=ro"
        tables_out = []
        try:
            conn = sqlite3.connect(uri, uri=True)
        except sqlite3.Error as exc:
            raise HarnessError(f"cannot open sqlite archive {rel}: {exc}") from exc
        try:
            cur = conn.cursor()
            for table in ("threads_archive", "thread_nodes_archive"):
                cur.execute(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name=?",
                    (table,),
                )
                if cur.fetchone() is None:
                    continue
                cur.execute(f"PRAGMA table_info({table})")
                columns = [row[1] for row in cur.fetchall()]
                if table == "threads_archive":
                    cur.execute(
                        "SELECT thread_id,session_id,title,status,summary,invariants,"
                        "node_ids,created_at,closed_at FROM threads_archive "
                        "ORDER BY thread_id"
                    )
                else:
                    cur.execute(
                        "SELECT node_id,thread_id,kind,label,payload,created_at "
                        "FROM thread_nodes_archive ORDER BY rowid"
                    )
                rows = [list(row) for row in cur.fetchall()]
                tables_out.append(
                    {"name": table, "columns": columns, "rows": rows}
                )
        except sqlite3.Error as exc:
            raise HarnessError(f"cannot read sqlite archive {rel}: {exc}") from exc
        finally:
            conn.close()
        result[rel] = {"tables": tables_out}
    return result


def snapshot_ledger_artifacts(workspace: Path) -> Dict[str, Any]:
    ledger_dir = workspace / ".gkh" / "ledger"
    if not ledger_dir.is_dir():
        return {}
    collected: Dict[str, Any] = {}
    for dirpath, dirnames, filenames in os.walk(ledger_dir, followlinks=False):
        dirnames.sort()
        for name in sorted(filenames):
            p = Path(dirpath) / name
            if p.is_symlink() or not p.is_file():
                continue
            rel = str(p.relative_to(ledger_dir)).replace(os.sep, "/")
            raw = p.read_text(encoding="utf-8", errors="replace")
            if rel.endswith(".jsonl"):
                lines_out = []
                for line in raw.splitlines():
                    if not line.strip():
                        continue
                    try:
                        lines_out.append(json.loads(line))
                    except Exception:
                        lines_out.append({"__unparseable__": line})
                collected[rel] = lines_out
            elif rel.endswith(".json"):
                try:
                    collected[rel] = json.loads(raw)
                except Exception:
                    collected[rel] = {"__unparseable__": raw}
            else:
                collected[rel] = {"__unparseable__": raw}
    return {k: collected[k] for k in sorted(collected)}


def snapshot_home_files(home: Path) -> Dict[str, Any]:
    out: List[Tuple[str, Any]] = []
    if home.is_dir():
        for dirpath, dirnames, filenames in os.walk(home, followlinks=False):
            dirnames.sort()
            for name in sorted(filenames):
                p = Path(dirpath) / name
                if p.is_symlink() or not p.is_file():
                    continue
                rel = str(p.relative_to(home)).replace(os.sep, "/")
                data = p.read_bytes()
                text = None
                if len(data) <= 65536:
                    try:
                        text = data.decode("utf-8")
                    except UnicodeDecodeError:
                        text = None
                out.append(
                    (
                        rel,
                        {
                            "bytes": len(data),
                            "sha256": hashlib.sha256(data).hexdigest(),
                            "text": text,
                        },
                    )
                )
    out.sort(key=lambda item: item[0])
    return {k: v for k, v in out}


def snapshot_temp_files(tmp_root: Path, excluded_top: set) -> Dict[str, Any]:
    out: List[Tuple[str, Any]] = []

    def walk(directory: Path, rel_prefix: str, top_level: bool) -> None:
        try:
            entries = sorted(os.scandir(directory), key=lambda e: e.name)
        except OSError:
            return
        for entry in entries:
            rel = entry.name if not rel_prefix else posixpath.join(rel_prefix, entry.name)
            if top_level and entry.name in excluded_top:
                continue
            if entry.is_symlink():
                continue
            if entry.is_dir(follow_symlinks=False):
                walk(Path(entry.path), rel, False)
            elif entry.is_file(follow_symlinks=False):
                p = Path(entry.path)
                out.append((rel, {"bytes": p.stat().st_size, "sha256": sha256_file(p)}))

    walk(tmp_root, "", True)
    out.sort(key=lambda item: item[0])
    return {k: v for k, v in out}


def snapshot_git_head(workspace: Path, session_env: Dict[str, str]) -> Optional[str]:
    try:
        proc = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=str(workspace),
            env=session_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            timeout=10,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    return proc.stdout.strip()


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

def run_scenario(scenario: dict) -> dict:
    errors = schema_check.validate_file(
        scenario, str(SCHEMA_DIR / "scenario.schema.json")
    )
    if errors:
        raise HarnessError("scenario schema validation failed: " + "; ".join(errors[:10]))

    keep_tmp = os.environ.get("GKH_PARITY_KEEP_TMP") == "1"
    tmp_root = Path(os.path.realpath(tempfile.mkdtemp(prefix="gkh-phase2-")))
    try:
        session_cfg = scenario.get("session") or {}
        workspace_name = session_cfg.get("workspace_name", "ws")
        session_id = session_cfg.get("session_id") or f"{workspace_name}-session"
        atheneum_db_rel = session_cfg.get("atheneum_db_rel", "missing_atheneum.db")

        workspace = (tmp_root / workspace_name).resolve()
        atheneum_db_path = str(tmp_root / atheneum_db_rel)
        session_env = build_session_env(str(tmp_root), session_id)

        setup_fixture(scenario, tmp_root, workspace, session_env)

        # Switch this process to the exact session env BEFORE importing the oracle.
        saved_keep_tmp = keep_tmp
        os.environ.clear()
        os.environ.update(session_env)
        os.chdir(str(workspace))
        if str(ORACLE_SRC) not in sys.path:
            sys.path.insert(0, str(ORACLE_SRC))

        from grounded_kernel import kernel as kernel_mod
        from grounded_kernel import ledger as ledger_mod
        from grounded_kernel import receipts as receipts_mod
        from grounded_kernel import responses as responses_mod

        k = kernel_mod.connect(
            project_or_db=None,
            cwd=str(workspace),
            atheneum_db=atheneum_db_path,
        )
        modules = {
            "kernel": kernel_mod,
            "ledger": ledger_mod,
            "receipts": receipts_mod,
            "responses": responses_mod,
        }
        dispatcher = Dispatcher(k, str(workspace), modules)
        operations = [dispatcher.dispatch(op) for op in scenario["operations"]]

        snapshot = {
            "workspace_files": snapshot_workspace_files(workspace),
            "sqlite_archives": snapshot_sqlite_archives(workspace),
            "ledger_artifacts": snapshot_ledger_artifacts(workspace),
            "home_files": snapshot_home_files(tmp_root / "home"),
            "temp_files": snapshot_temp_files(
                tmp_root, {workspace_name, "home", "tmp", "bin"}
            ),
            "workspace_git_head": snapshot_git_head(workspace, session_env),
        }

        result = {
            "schema_version": "gkh-result/1.0",
            "scenario_id": scenario["id"],
            "session": {
                "workspace_name": workspace_name,
                "project": k.project,
                "session_id": k._session_id,
                "cwd": str(workspace),
                "atheneum_db": str(k._atheneum_db),
                "git_head": k._git_head,
            },
            "operations": operations,
            "snapshot": snapshot,
        }
        return result
    finally:
        if not keep_tmp:
            shutil.rmtree(tmp_root, ignore_errors=True)


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Phase 2 parity oracle runner")
    parser.add_argument("--input", required=True, help="scenario JSON path")
    parser.add_argument(
        "--output",
        default=None,
        help="result JSON path (or '-' / omitted for stdout)",
    )
    ns = parser.parse_args(argv)
    try:
        input_path = Path(ns.input)
        try:
            raw = input_path.read_text(encoding="utf-8")
            scenario = json.loads(raw)
        except Exception as exc:
            raise HarnessError(f"cannot read scenario {input_path}: {exc}") from exc
        if not isinstance(scenario, dict):
            raise HarnessError("scenario JSON root must be an object")
        result = run_scenario(scenario)
        text = json.dumps(result, ensure_ascii=True, indent=2) + "\n"
        if ns.output is None or ns.output == "-":
            sys.stdout.write(text)
        else:
            out_path = Path(ns.output)
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(text, encoding="utf-8")
        return 0
    except HarnessError as exc:
        sys.stderr.write(f"oracle_runner: harness error: {exc}\n")
        return 2
    except Exception as exc:  # unexpected harness crash is exit 2
        sys.stderr.write(
            f"oracle_runner: harness error: {type(exc).__name__}: {exc}\n"
        )
        return 2


if __name__ == "__main__":
    sys.exit(main())
