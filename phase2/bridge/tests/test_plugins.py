"""End-to-end tests against the real gitops, repomap, and ci plugins."""

from __future__ import annotations

import json
import unittest
from pathlib import Path

from bridge_testlib import Sidecar, TempSession, verify_receipt_seal


class PluginTestBase(unittest.TestCase):
    def setUp(self):
        self.temp = TempSession(prefix="gkh-bridge-plugin-")
        self.addCleanup(self.temp.cleanup)
        self.sidecars = []

    def tearDown(self):
        for sidecar in self.sidecars:
            sidecar.close()

    def new_sidecar(self, **kwargs):
        sidecar = Sidecar(self.temp, **kwargs)
        self.sidecars.append(sidecar)
        return sidecar

    def assert_receipts_valid(self, sidecar, invoke_id, result):
        receipts = result["receipts"]
        self.assertEqual(receipts, sidecar.issued_by_invoke.get(invoke_id, []))
        for receipt in receipts:
            self.assertEqual(
                list(receipt.keys()),
                [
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
                ],
            )
            self.assertTrue(verify_receipt_seal(receipt))


class GitOpsTests(PluginTestBase):
    def setUp(self):
        super().setUp()
        self.temp.write_file("tracked.txt", "hello\n")
        self.temp.init_git_repo(branch="main", commit_message="initial commit")
        self.temp.write_file("tracked.txt", "hello\nworld\n")
        self.temp.git_commit("second commit")
        self.head = self.temp.git_head()

    def test_git_status_diff_log_clean_dirty_and_receipts(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")

        # Clean repository status.
        msg = sidecar.invoke("gitops", "git_status", {"path": "."}, budget=400)
        result = msg["result"]
        self.assertEqual(
            list(result.keys()),
            ["kind", "verb_name", "payload", "receipts", "budget"],
        )
        self.assertEqual(result["kind"], "response")
        self.assertEqual(result["verb_name"], "gitops.git_status")
        self.assertEqual(result["budget"], 400)
        payload = result["payload"]
        self.assertEqual(
            list(payload.keys()), ["available", "path", "status"]
        )
        expected_clean = self.temp.run(
            ["git", "status", "--porcelain", "-b"]
        ).stdout
        self.assertEqual(payload["available"], True)
        self.assertEqual(payload["path"], str(self.temp.ws.resolve()))
        self.assertEqual(payload["status"], expected_clean)
        self.assertTrue(payload["status"].startswith("## main"))
        self.assertEqual(payload["status"].strip(), "## main")
        invoke_id = f"h{sidecar.request_seq}"
        self.assert_receipts_valid(sidecar, invoke_id, result)
        self.assertEqual(len(result["receipts"]), 1)
        receipt = result["receipts"][0]
        self.assertEqual(receipt["argv"], ["git", "status", "--porcelain", "-b"])
        self.assertEqual(receipt["cwd"], str(self.temp.ws.resolve()))
        self.assertEqual(receipt["returncode"], 0)
        self.assertEqual(receipt["stdout"], expected_clean)
        self.assertEqual(receipt["stderr"], "")
        self.assertFalse(receipt["timed_out"])
        self.assertEqual(receipt["stdin"], "")
        exec_req = sidecar.exec_requests[-1]
        self.assertEqual(exec_req["invoke_id"], invoke_id)
        self.assertEqual(exec_req["plugin"], "gitops")
        self.assertEqual(exec_req["verb"], "git_status")
        self.assertIsNone(exec_req["timeout"])
        self.assertIsNone(exec_req["env"])
        self.assertEqual(exec_req["cwd"], str(self.temp.ws.resolve()))

        # Dirty working tree: modified tracked + untracked file.
        self.temp.write_file("tracked.txt", "hello\nworld\nagain\n")
        self.temp.write_file("new.txt", "new\n")
        dirty = sidecar.invoke("gitops", "git_status", {"path": "."})["result"]
        expected_dirty = self.temp.run(
            ["git", "status", "--porcelain", "-b"]
        ).stdout
        self.assertEqual(dirty["payload"]["available"], True)
        self.assertEqual(dirty["payload"]["status"], expected_dirty)
        self.assertIn(" M tracked.txt", dirty["payload"]["status"])
        self.assertIn("?? new.txt", dirty["payload"]["status"])

        # Unstaged diff.
        diff = sidecar.invoke(
            "gitops", "git_diff", {"path": ".", "staged": False}, budget=400
        )["result"]
        expected_diff = self.temp.run(["git", "diff"]).stdout
        self.assertEqual(diff["kind"], "response")
        self.assertEqual(diff["payload"]["available"], True)
        self.assertEqual(diff["payload"]["staged"], False)
        self.assertEqual(diff["payload"]["diff"], expected_diff)
        self.assertIn("+again", diff["payload"]["diff"])
        self.assert_receipts_valid(
            sidecar, f"h{sidecar.request_seq}", diff
        )

        # Staged diff (git add tracked.txt).
        self.assertEqual(
            self.temp.run(["git", "add", "tracked.txt"]).returncode, 0
        )
        staged = sidecar.invoke(
            "gitops", "git_diff", {"path": ".", "staged": True}, budget=450
        )["result"]
        expected_staged = self.temp.run(["git", "diff", "--staged"]).stdout
        self.assertEqual(staged["budget"], 450)
        self.assertEqual(staged["payload"]["staged"], True)
        self.assertEqual(staged["payload"]["diff"], expected_staged)
        self.assertIn("+again", staged["payload"]["diff"])
        receipt = staged["receipts"][0]
        self.assertEqual(receipt["argv"], ["git", "diff", "--staged"])

        # git_log with limit and custom budget.
        log = sidecar.invoke(
            "gitops", "git_log", {"path": ".", "limit": 2}, budget=700
        )["result"]
        expected_log = self.temp.run(
            ["git", "log", "-n2", "--oneline"]
        ).stdout
        self.assertEqual(log["budget"], 700)
        self.assertEqual(log["payload"]["available"], True)
        self.assertEqual(log["payload"]["limit"], 2)
        self.assertEqual(log["payload"]["log"], expected_log)
        self.assertEqual(len(expected_log.strip().splitlines()), 2)
        self.assertEqual(log["receipts"][0]["argv"], ["git", "log", "-n2", "--oneline"])
        self.assert_receipts_valid(sidecar, f"h{sidecar.request_seq}", log)

    def test_unicode_payload_is_ascii_on_wire_and_roundtrips(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        self.temp.write_file("tracked.txt", "emoji 😀 and é — dash\n")
        diff = sidecar.invoke("gitops", "git_diff", {"path": "."})["result"]
        self.assertIn("😀", diff["payload"]["diff"])
        self.assertIn("é", diff["payload"]["diff"])
        raw = sidecar.raw_stdout_frames[-1].decode("ascii")
        self.assertIn("\\ud83d\\ude00", raw)
        self.assertIn("\\u00e9", raw)

    def test_cwd_outside_workspace_quarantines_with_kernel_error(self):
        outside = self.temp.root / "outside"
        outside.mkdir()
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        result = sidecar.invoke(
            "gitops", "git_status", {"path": "../outside"}
        )["result"]
        self.assertEqual(
            list(result.keys()), ["kind", "failure"]
        )
        self.assertEqual(result["kind"], "quarantined")
        expected_failure = (
            "gitops.git_status raised KernelError: host.exec denied: "
            f"cwd outside workspace: {outside.resolve()}"
        )
        self.assertEqual(result["failure"], expected_failure)
        self.assertEqual(
            sidecar.issued_by_invoke.get(f"h{sidecar.request_seq}", []), []
        )
        # Later invokes are refused by the sidecar cache as quarantined.
        refused = sidecar.invoke("gitops", "git_status", {"path": "."})
        self.assertIn("error", refused)
        self.assertEqual(refused["error"]["code"], -32003)
        self.assertEqual(
            refused["error"]["data"]["kind"], "quarantined"
        )
        self.assertEqual(
            refused["error"]["data"]["quarantine_reason"], expected_failure
        )
        sticky = sidecar.manifest("gitops")["result"]
        self.assertEqual(sticky["status"], "quarantined")
        self.assertIsNone(sticky["manifest"])
        self.assertIsNone(sticky["verbs"])
        self.assertEqual(sticky["quarantine_reason"], expected_failure)

    def test_non_allowlisted_executable_denied_and_quarantined(self):
        sidecar = self.new_sidecar(allowed_exec=("bash",))
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        result = sidecar.invoke(
            "gitops", "git_status", {"path": "."}
        )["result"]
        self.assertEqual(result["kind"], "quarantined")
        self.assertEqual(
            result["failure"],
            "gitops.git_status raised KernelError: host.exec denied: "
            "executable not allowlisted: 'git'",
        )

    def test_host_exec_error_message_propagates_as_kernel_error(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        message = (
            "required CLI not found on PATH: 'git' "
            "([Errno 2] No such file or directory: 'git'). "
            "The kernel orchestrates real local CLIs; install it or fix PATH."
        )
        sidecar.forced_exec_error = {
            "code": -32011,
            "message": message,
            "data": {
                "kind": "spawn_failed",
                "argv": ["git"],
                "reason": "spawn_failed",
            },
        }
        result = sidecar.invoke(
            "gitops", "git_status", {"path": "."}
        )["result"]
        self.assertEqual(result["kind"], "quarantined")
        self.assertEqual(
            result["failure"],
            f"gitops.git_status raised KernelError: {message}",
        )

    def test_invalid_cwd_denied_honestly(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("gitops")["result"]["status"], "loaded")
        missing = self.temp.ws / "missing-dir"
        result = sidecar.invoke(
            "gitops", "git_status", {"path": "missing-dir"}
        )["result"]
        self.assertEqual(result["kind"], "quarantined")
        self.assertEqual(
            result["failure"],
            "gitops.git_status raised KernelError: host.exec denied: "
            f"invalid cwd: {missing}",
        )


class RepomapTests(PluginTestBase):
    def setUp(self):
        super().setUp()
        self.temp.write_file(
            "pyproject.toml",
            "[project]\nname = 'demo'\nversion = '0.1.0'\n",
        )
        self.temp.write_file("main.py", "print('hi')\n")
        self.temp.write_file("src/lib.py", "x = 1\n")
        self.temp.write_file(
            "tests/test_a.py",
            "import unittest\n"
            "class T(unittest.TestCase):\n"
            "    def test_ok(self):\n"
            "        self.assertTrue(True)\n",
        )
        self.temp.write_file("README.md", "# demo\n")
        self.temp.write_file(
            "conductor/tracks/t1/metadata.json", '{"status": "READY"}'
        )
        self.temp.write_file(
            "conductor/tracks/t2/metadata.json", '{"status": "ARCHIVED"}'
        )
        self.temp.init_git_repo(branch="main", commit_message="initial commit")
        self.head = self.temp.git_head()

    def test_map_repo_real_project(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("repomap")["result"]["status"], "loaded")
        result = sidecar.invoke(
            "repomap", "map_repo", {"path": "."}, budget=800
        )["result"]
        self.assertEqual(result["kind"], "response")
        self.assertEqual(result["verb_name"], "repomap.map_repo")
        self.assertEqual(result["budget"], 800)
        payload = result["payload"]
        self.assertEqual(
            list(payload.keys()),
            [
                "path",
                "exists",
                "languages",
                "manifests",
                "build_cmd",
                "test_cmd",
                "verify_cmd_suggested",
                "kernel_patterns_suggested",
                "src_dirs",
                "test_dirs",
                "entry_points",
                "code_index",
                "git",
                "conductor",
            ],
        )
        self.assertEqual(payload["path"], str(self.temp.ws.resolve()))
        self.assertEqual(payload["exists"], True)
        self.assertEqual(payload["languages"], [{"lang": "Python", "share": 1.0}])
        self.assertEqual(payload["manifests"], {"python": "pyproject.toml"})
        self.assertEqual(payload["build_cmd"], "pip install -e .")
        self.assertEqual(
            payload["test_cmd"], "python -m unittest discover -s tests"
        )
        self.assertEqual(
            payload["verify_cmd_suggested"],
            "python -m unittest discover -s tests",
        )
        self.assertIsNone(payload["kernel_patterns_suggested"])
        self.assertEqual(payload["src_dirs"], ["src"])
        self.assertEqual(payload["test_dirs"], ["tests"])
        self.assertEqual(payload["entry_points"], ["main.py"])
        self.assertEqual(
            payload["code_index"], {"magellan_db": None, "present": False}
        )
        self.assertEqual(
            payload["git"],
            {"head": self.head, "branch": "main", "dirty": False},
        )
        self.assertEqual(payload["conductor"], {"tracks": 2, "ready": 1})

        receipts = result["receipts"]
        self.assertEqual(len(receipts), 3)
        self.assert_receipts_valid(
            sidecar, f"h{sidecar.request_seq}", result
        )
        self.assertEqual(
            [r["argv"][:3] for r in receipts],
            [
                ["git", "-C", str(self.temp.ws.resolve())],
                ["git", "-C", str(self.temp.ws.resolve())],
                ["git", "-C", str(self.temp.ws.resolve())],
            ],
        )
        self.assertEqual(
            [r["argv"][3:] for r in receipts],
            [
                ["rev-parse", "HEAD"],
                ["rev-parse", "--abbrev-ref", "HEAD"],
                ["status", "--porcelain"],
            ],
        )
        for receipt in receipts:
            self.assertEqual(receipt["cwd"], str(self.temp.ws.resolve()))
            self.assertEqual(receipt["returncode"], 0)
        for req in sidecar.exec_requests[-3:]:
            self.assertIsNone(req["cwd"])
            self.assertIsNone(req["timeout"])
            self.assertIsNone(req["env"])

    def test_map_repo_nonexistent_path(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("repomap")["result"]["status"], "loaded")
        result = sidecar.invoke(
            "repomap", "map_repo", {"path": "nope"}, budget=800
        )["result"]
        self.assertEqual(result["kind"], "response")
        expected = str(self.temp.ws.resolve() / "nope")
        self.assertEqual(
            result["payload"],
            {
                "path": expected,
                "exists": False,
                "available": False,
                "reason": f"Path '{expected}' does not exist",
            },
        )
        self.assertEqual(result["receipts"], [])


class CiTests(PluginTestBase):
    def test_ci_pass_and_fail_digest_logs_and_receipts(self):
        sidecar = self.new_sidecar()
        self.assertEqual(sidecar.manifest("ci")["result"]["status"], "loaded")
        pass_cmd = "printf 'Ran 3 tests in 0.042s\\n\\nOK\\n'"
        pass_result = sidecar.invoke(
            "ci", "ci", {"verify_cmd": pass_cmd}, budget=600
        )["result"]
        self.assertEqual(pass_result["kind"], "response")
        self.assertEqual(pass_result["verb_name"], "ci.ci")
        self.assertEqual(pass_result["budget"], 600)
        payload = pass_result["payload"]
        self.assertEqual(
            list(payload.keys()),
            [
                "available",
                "verdict",
                "path",
                "verify_cmd",
                "total_tests",
                "passed_tests",
                "failed_tests",
                "duration_s",
                "failure_signatures",
                "log_path",
            ],
        )
        self.assertEqual(payload["available"], True)
        self.assertEqual(payload["verdict"], "pass")
        self.assertEqual(payload["path"], str(self.temp.ws.resolve()))
        self.assertEqual(payload["verify_cmd"], pass_cmd)
        self.assertEqual(payload["total_tests"], 3)
        self.assertEqual(payload["passed_tests"], 3)
        self.assertEqual(payload["failed_tests"], 0)
        self.assertEqual(payload["duration_s"], 0.042)
        self.assertEqual(payload["failure_signatures"], [])
        log_path = Path(payload["log_path"])
        self.assertEqual(log_path.parent, self.temp.home / ".gkh" / "logs")
        self.assertTrue(
            log_path.name.startswith(f"ci_{self.temp.ws.name}_")
        )
        self.assertTrue(log_path.name.endswith(".log"))
        log_text = log_path.read_text(encoding="utf-8")
        self.assertEqual(
            log_text,
            f"CMD: {pass_cmd}\nRETURNCODE: 0\n"
            "--- STDOUT ---\nRan 3 tests in 0.042s\n\nOK\n\n"
            "--- STDERR ---\n\n",
        )
        self.assertEqual(len(pass_result["receipts"]), 1)
        self.assert_receipts_valid(
            sidecar, f"h{sidecar.request_seq}", pass_result
        )
        receipt = pass_result["receipts"][0]
        self.assertEqual(receipt["argv"], ["bash", "-c", pass_cmd])
        self.assertEqual(receipt["cwd"], str(self.temp.ws.resolve()))
        self.assertEqual(receipt["returncode"], 0)
        self.assertFalse(receipt["timed_out"])
        exec_req = sidecar.exec_requests[-1]
        self.assertIsNone(exec_req["timeout"])
        self.assertIsNone(exec_req["env"])

        fail_cmd = (
            "printf 'FAIL: test_bad (tests.test_x.TestBad)\\n"
            "AssertionError: boom\\n\\nRan 4 tests in 0.020s\\n\\n"
            "FAILED (failures=1)\\n'; exit 1"
        )
        fail_result = sidecar.invoke(
            "ci", "ci", {"verify_cmd": fail_cmd, "path": "."}, budget=600
        )["result"]
        self.assertEqual(fail_result["kind"], "response")
        payload = fail_result["payload"]
        self.assertEqual(payload["available"], True)
        self.assertEqual(payload["verdict"], "fail")
        self.assertEqual(payload["path"], str(self.temp.ws.resolve()))
        self.assertEqual(payload["total_tests"], 4)
        self.assertEqual(payload["passed_tests"], 3)
        self.assertEqual(payload["failed_tests"], 1)
        self.assertEqual(payload["duration_s"], 0.02)
        self.assertEqual(
            payload["failure_signatures"],
            [
                "FAIL: test_bad (tests.test_x.TestBad)",
                "AssertionError: boom",
            ],
        )
        fail_log = Path(payload["log_path"])
        self.assertEqual(fail_log.parent, self.temp.home / ".gkh" / "logs")
        self.assertIn("RETURNCODE: 1", fail_log.read_text(encoding="utf-8"))
        self.assertEqual(fail_result["receipts"][0]["returncode"], 1)
        self.assert_receipts_valid(
            sidecar, f"h{sidecar.request_seq}", fail_result
        )

    def test_ci_registry_verify_cmd_from_isolated_home(self):
        # Registry in the isolated HOME supplies verify_cmd; no real ~/.gkh used.
        sidecar = self.new_sidecar()
        # Note: registry is read from $HOME/.gkh/registry.json by the plugin.
        registry = {
            "ws": {
                "name": "ws",
                "path": str(self.temp.ws.resolve()),
                "verify_cmd": "printf 'Ran 1 test in 0.005s\\n\\nOK\\n'",
                "env": {},
            }
        }
        self.temp.write_file(
            "home/.gkh/registry.json",
            json.dumps(registry),
            cwd=self.temp.root,
        )
        self.assertEqual(sidecar.manifest("ci")["result"]["status"], "loaded")
        result = sidecar.invoke("ci", "ci", {}, budget=600)["result"]
        self.assertEqual(result["kind"], "response")
        payload = result["payload"]
        self.assertEqual(payload["verdict"], "pass")
        self.assertEqual(payload["verify_cmd"], registry["ws"]["verify_cmd"])
        self.assertEqual(payload["total_tests"], 1)
        self.assertEqual(payload["passed_tests"], 1)
        self.assertEqual(payload["path"], str(self.temp.ws.resolve()))


if __name__ == "__main__":
    unittest.main()
