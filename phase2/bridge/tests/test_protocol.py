"""Protocol tests: NDJSON JSON-RPC framing, discovery, errors, lifecycle."""

from __future__ import annotations

import json
import time
import unittest

from bridge_testlib import (
    Sidecar,
    TempSession,
    oracle_manifest,
    oracle_registry,
)


class ProtocolTests(unittest.TestCase):
    def setUp(self):
        self.temp = TempSession(prefix="gkh-bridge-proto-")
        self.addCleanup(self.temp.cleanup)
        self.sidecars = []

    def tearDown(self):
        for sidecar in self.sidecars:
            sidecar.close()

    def new_sidecar(self, **kwargs):
        sidecar = Sidecar(self.temp, **kwargs)
        self.sidecars.append(sidecar)
        return sidecar

    def test_list_plugins_matches_real_registry(self):
        sidecar = self.new_sidecar()
        msg = sidecar.list_plugins()
        self.assertNotIn("error", msg)
        result = msg["result"]
        self.assertEqual(list(result.keys()), ["registry", "listing", "count"])
        expected = oracle_registry(self.temp)
        self.assertEqual(result["count"], 13)
        self.assertEqual(result["count"], len(expected))
        self.assertEqual(list(result["registry"].keys()), sorted(expected))
        self.assertEqual(list(result["listing"].keys()), sorted(expected))
        for name in sorted(expected):
            got = result["registry"][name]
            self.assertEqual(list(got.keys()), ["module", "purpose", "verbs"])
            self.assertEqual(got["module"], expected[name]["module"])
            self.assertEqual(got["purpose"], expected[name]["purpose"])
            # insertion order of verbs is observable in unknown-verb output
            self.assertEqual(list(got["verbs"].keys()), list(expected[name]["verbs"].keys()))
            self.assertEqual(got["verbs"], expected[name]["verbs"])
            self.assertEqual(
                result["listing"][name],
                f"{name} — {expected[name]['purpose']}",
            )
        for frame in sidecar.raw_stdout_frames:
            json.loads(frame.decode("ascii"))

    def test_manifest_matches_real_plugin_modules(self):
        sidecar = self.new_sidecar()
        for plugin in ("gitops", "repomap", "ci"):
            msg = sidecar.manifest(plugin)
            self.assertNotIn("error", msg)
            result = msg["result"]
            self.assertEqual(
                list(result.keys()),
                ["plugin", "status", "manifest", "verbs", "quarantine_reason"],
            )
            self.assertEqual(result["plugin"], plugin)
            self.assertEqual(result["status"], "loaded")
            self.assertIsNone(result["quarantine_reason"])
            oracle = oracle_manifest(plugin, self.temp)
            self.assertEqual(result["manifest"], oracle["manifest"])
            self.assertEqual(list(result["manifest"].keys()), list(oracle["manifest"].keys()))
            self.assertEqual(result["verbs"], oracle["verbs"])
            self.assertEqual(list(result["verbs"].keys()), list(oracle["verbs"].keys()))
            # Repeated manifest is served from the same loaded cache.
            again = sidecar.manifest(plugin)["result"]
            self.assertEqual(again, result)

    def test_unknown_plugin_error_exact(self):
        sidecar = self.new_sidecar()
        registry = oracle_registry(self.temp)
        names = ", ".join(sorted(registry))
        expected_message = f"Unknown plugin 'ghost'. Registered plugins: {names}"
        for msg in (
            sidecar.manifest("ghost"),
            sidecar.invoke("ghost", "anything", {}),
        ):
            self.assertIn("error", msg)
            err = msg["error"]
            self.assertEqual(err["code"], -32001)
            self.assertEqual(err["message"], expected_message)
            self.assertEqual(
                err["data"], {"kind": "unknown_plugin", "plugin": "ghost"}
            )
            self.assertNotIn("result", msg)

    def test_unknown_verb_error_exact_and_does_not_quarantine(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        oracle_verbs = oracle_manifest("gitops", self.temp)["verbs"]
        usage = "\n".join(f"  {line}" for line in oracle_verbs.values())
        expected = (
            "Unknown verb 'nope' on plugin 'gitops'.\n"
            f"Valid plugin verbs:\n{usage}"
        )
        msg = sidecar.invoke("gitops", "nope", {})
        self.assertIn("error", msg)
        err = msg["error"]
        self.assertEqual(err["code"], -32002)
        self.assertEqual(err["message"], expected)
        self.assertEqual(
            err["data"],
            {
                "kind": "unknown_verb",
                "plugin": "gitops",
                "verb": "nope",
                "verbs": oracle_verbs,
            },
        )
        # Handle is still usable (unknown verb never quarantines).
        ok = sidecar.invoke("gitops", "git_status", {"path": "."})["result"]
        self.assertEqual(ok["kind"], "response")
        self.assertEqual(ok["verb_name"], "gitops.git_status")

    def test_malformed_frames_and_invalid_params(self):
        sidecar = self.new_sidecar()
        sidecar.write_raw("{not json\n")
        msg = sidecar.read_message()
        self.assertEqual(msg["id"], None)
        self.assertEqual(msg["error"]["code"], -32700)
        self.assertIn("Parse error", msg["error"]["message"])

        sidecar.write_raw("[]\n")
        msg = sidecar.read_message()
        self.assertEqual(msg["id"], None)
        self.assertEqual(msg["error"]["code"], -32600)

        sidecar.write_raw('{"jsonrpc":"2.0","id":"h1"}\n')
        msg = sidecar.read_message()
        self.assertEqual(msg["error"]["code"], -32600)

        sidecar.write_raw(
            '{"jsonrpc":"2.0","id":"h2","method":"bogus","params":{}}\n'
        )
        msg = sidecar.read_message()
        self.assertEqual(msg["id"], "h2")
        self.assertEqual(msg["error"]["code"], -32601)

        sidecar.write_raw(
            '{"jsonrpc":"2.0","id":"h3","method":"manifest","params":"nope"}\n'
        )
        msg = sidecar.read_message()
        self.assertEqual(msg["id"], "h3")
        self.assertEqual(msg["error"]["code"], -32602)

        sidecar.write_raw(
            '{"jsonrpc":"2.0","id":"h4","method":"manifest","params":{}}\n'
        )
        msg = sidecar.read_message()
        self.assertEqual(msg["id"], "h4")
        self.assertEqual(msg["error"]["code"], -32602)

        # Empty lines are ignored; the sidecar still serves valid requests.
        sidecar.write_raw("\n\n")
        listed = sidecar.list_plugins()
        self.assertEqual(listed["result"]["count"], 13)
        self.assertIsNone(sidecar.proc.poll())

    def test_invalid_invoke_params(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        session = self.temp.session()
        # args must be an object
        msg = sidecar.invoke("gitops", "git_status", args=[])
        self.assertEqual(msg["error"]["code"], -32602)
        # session must carry required fields
        msg = sidecar.request(
            "invoke",
            {
                "plugin": "gitops",
                "verb": "git_status",
                "verb_name": "gitops.git_status",
                "args": {},
                "budget": 400,
                "session": {"workspace": str(self.temp.ws)},
            },
        )
        self.assertEqual(msg["error"]["code"], -32602)
        # Missing plugin/verb
        msg = sidecar.request(
            "manifest", {"plugin": "", "session": session}
        )
        self.assertEqual(msg["error"]["code"], -32602)

    def test_nested_message_while_awaiting_callback_exits_nonzero(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        request_id = sidecar.send_request_raw(
            "invoke",
            {
                "plugin": "gitops",
                "verb": "git_status",
                "verb_name": "gitops.git_status",
                "args": {"path": "."},
                "budget": 400,
                "session": self.temp.session(),
            },
        )
        self.assertTrue(request_id.startswith("h"))
        callback = sidecar.read_message(timeout=10)
        self.assertEqual(callback["method"], "host.exec")
        self.assertEqual(callback["params"]["plugin"], "gitops")
        self.assertEqual(callback["params"]["verb"], "git_status")
        # Host sends a nested request instead of responding to callback id.
        sidecar.write_obj(
            {
                "jsonrpc": "2.0",
                "id": "h99",
                "method": "list_plugins",
                "params": {},
            }
        )
        returncode = sidecar.proc.wait(timeout=5)
        self.assertNotEqual(returncode, 0)
        self.assertIn("nested", sidecar.stderr_tail())
        self.assertEqual(sidecar.proc.poll(), returncode)
        # process is gone; reading stdout must hit EOF, not hang.
        with self.assertRaises(EOFError):
            sidecar.read_message(timeout=2)

    def test_kill_mid_invoke_reaps_process(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        sidecar.send_request_raw(
            "invoke",
            {
                "plugin": "gitops",
                "verb": "git_status",
                "verb_name": "gitops.git_status",
                "args": {"path": "."},
                "budget": 400,
                "session": self.temp.session(),
            },
        )
        callback = sidecar.read_message(timeout=10)
        self.assertEqual(callback["method"], "host.exec")
        rc = sidecar.kill()
        self.assertIsNotNone(rc)
        self.assertIsNotNone(sidecar.proc.poll())
        # stdout pipe reaches EOF promptly (no live child holding it).
        with self.assertRaises(EOFError):
            sidecar.read_message(timeout=2)

    def test_broker_timeout_returns_timed_out_receipt_not_quarantine(self):
        sidecar = self.new_sidecar(default_timeout=0.25)
        self.assertEqual(sidecar.manifest("ci")["result"]["status"], "loaded")
        cmd = "sleep 5; printf 'Ran 1 test in 0.001s\\n\\nOK\\n'"
        started = time.monotonic()
        msg = sidecar.invoke("ci", "ci", {"verify_cmd": cmd}, budget=600)
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 4.0)
        result = msg["result"]
        self.assertEqual(result["kind"], "response")
        payload = result["payload"]
        self.assertEqual(payload["verdict"], "fail")
        self.assertEqual(payload["verify_cmd"], cmd)
        self.assertEqual(payload["total_tests"], 0)
        self.assertEqual(payload["passed_tests"], 0)
        self.assertEqual(payload["failed_tests"], 0)
        self.assertEqual(payload["failure_signatures"], [])
        receipts = result["receipts"]
        self.assertEqual(len(receipts), 1)
        receipt = receipts[0]
        self.assertTrue(receipt["timed_out"])
        self.assertEqual(receipt["returncode"], -1)
        self.assertIn(
            "[grounded-kernel] TIMEOUT after 0.25s; output above is partial.",
            receipt["stderr"],
        )
        issued = sidecar.issued_by_invoke[f"h{sidecar.request_seq}"]
        self.assertEqual(receipts, issued)
        with open(payload["log_path"], encoding="utf-8") as log_file:
            log_text = log_file.read()
        self.assertIn("RETURNCODE: -1", log_text)

    def test_shutdown_replies_ok_and_exits_zero(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.list_plugins()["result"]["count"], 13)
        frames_before = len(sidecar.raw_stdout_frames)
        rc = sidecar.shutdown()
        self.assertEqual(rc, 0)
        self.assertEqual(sidecar.proc.poll(), 0)
        # Exactly one new stdout frame: the shutdown response.
        self.assertEqual(len(sidecar.raw_stdout_frames), frames_before + 1)
        self.assertEqual(sidecar.stderr_lines, [])

    def test_oversized_frame_is_rejected(self):
        sidecar = self.new_sidecar()
        oversized = b'{"jsonrpc":"2.0","id":"h1","method":"list_plugins","params":{}}' + (
            b" " * (16 * 1024 * 1024)
        ) + b"\n"
        try:
            sidecar.proc.stdin.write(oversized)
            sidecar.proc.stdin.flush()
        except (BrokenPipeError, OSError):
            pass
        try:
            sidecar.proc.stdin.close()
        except Exception:
            pass
        rc = sidecar.proc.wait(timeout=10)
        self.assertNotEqual(rc, 0)
        self.assertIn("frame exceeds 16 MiB", sidecar.stderr_tail())


if __name__ == "__main__":
    unittest.main()
