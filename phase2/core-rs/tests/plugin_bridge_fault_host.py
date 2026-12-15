#!/usr/bin/env python3
"""Test-only NDJSON protocol fault injector for plugin bridge tests.

This script is NOT a plugin host.  Production and plugin behavior tests always
use the real ``phase2/bridge/plugin_host.py``.  This peer only exists to make
failure/policy injection possible from the Rust bridge tests: malformed and
oversized frames, an abrupt process exit mid-invoke, and custom ``host.exec``
callback requests whose policy outcomes need to be observed end-to-end.

Mode is selected with the ``GKH_TEST_BRIDGE_FAULT`` environment variable:
``bad_json``, ``oversize``, ``crash``, or ``policy``.
"""

from __future__ import annotations

import json
import os
import sys


def _write(obj: dict) -> None:
    line = json.dumps(obj, ensure_ascii=True, separators=(",", ":"))
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def _read_message():
    while True:
        raw = sys.stdin.buffer.readline()
        if raw == b"":
            return None
        text = raw.decode("utf-8")
        if text.strip() == "":
            continue
        return json.loads(text)


def _manifest_result(plugin: str) -> dict:
    return {
        "plugin": plugin,
        "status": "loaded",
        "manifest": {"name": plugin, "purpose": "fault-injector"},
        "verbs": {
            "git_status": "git_status(path: str = '.') -> fault callback probe",
            "map_repo": "map_repo(path: str, budget: int = 800) -> fault callback probe",
            "ci": "ci(path: str = None, verify_cmd: str = None) -> fault callback probe",
        },
        "quarantine_reason": None,
    }


def _handle_policy(msg: dict) -> dict:
    params = msg.get("params") or {}
    if msg.get("method") == "manifest":
        return {
            "jsonrpc": "2.0",
            "id": msg.get("id"),
            "result": _manifest_result(params.get("plugin", "gitops")),
        }
    if msg.get("method") != "invoke":
        return {
            "jsonrpc": "2.0",
            "id": msg.get("id"),
            "error": {
                "code": -32601,
                "message": f"Method not found: {msg.get('method')}",
            },
        }
    args = params.get("args") or {}
    requests = args.get("requests") or []
    records = []
    receipts = []
    for index, req in enumerate(requests, start=1):
        callback_id = f"c{index}"
        callback = {
            "jsonrpc": "2.0",
            "id": callback_id,
            "method": "host.exec",
            "params": {
                "invoke_id": msg.get("id"),
                "plugin": params.get("plugin"),
                "verb": params.get("verb"),
                "argv": req.get("argv"),
                "cwd": req.get("cwd"),
                "timeout": req.get("timeout"),
                "env": req.get("env"),
            },
        }
        _write(callback)
        response = _read_message()
        if not isinstance(response, dict):
            raise SystemExit(2)
        if "error" in response:
            error = response["error"]
            records.append(
                {
                    "kind": "error",
                    "code": error.get("code"),
                    "message": error.get("message"),
                    "data": error.get("data"),
                }
            )
        else:
            receipt = (response.get("result") or {}).get("receipt")
            records.append({"kind": "result", "receipt": receipt})
            receipts.append(receipt)
    if args.get("tamper_receipt") and receipts:
        tampered = dict(receipts[0])
        tampered["stdout"] = "forged output"
        receipts = [tampered]
    return {
        "jsonrpc": "2.0",
        "id": msg.get("id"),
        "result": {
            "kind": "response",
            "verb_name": params.get("verb_name"),
            "payload": {"callbacks": records},
            "receipts": receipts,
            "budget": params.get("budget"),
        },
    }


def main() -> int:
    mode = os.environ.get("GKH_TEST_BRIDGE_FAULT", "")
    if mode == "bad_json":
        line = sys.stdin.buffer.readline()
        if not line:
            return 0
        sys.stdout.write("this is not json\n")
        sys.stdout.flush()
        return 0
    if mode == "oversize":
        line = sys.stdin.buffer.readline()
        if not line:
            return 0
        blob = b"a" * (16 * 1024 * 1024 + 1)
        payload = b'{"jsonrpc":"2.0","id":"h1","result":{"blob":"' + blob + b'"}}\n'
        try:
            sys.stdout.buffer.write(payload)
            sys.stdout.buffer.flush()
        except OSError:
            return 1
        return 0
    if mode == "crash":
        while True:
            msg = _read_message()
            if msg is None:
                return 0
            if msg.get("method") == "manifest":
                params = msg.get("params") or {}
                _write(
                    {
                        "jsonrpc": "2.0",
                        "id": msg.get("id"),
                        "result": _manifest_result(params.get("plugin", "gitops")),
                    }
                )
                continue
            if msg.get("method") == "shutdown":
                _write({"jsonrpc": "2.0", "id": msg.get("id"), "result": {"ok": True}})
                return 0
            return 1
    if mode == "policy":
        while True:
            msg = _read_message()
            if msg is None:
                return 0
            if msg.get("method") == "shutdown":
                _write({"jsonrpc": "2.0", "id": msg.get("id"), "result": {"ok": True}})
                return 0
            _write(_handle_policy(msg))
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
