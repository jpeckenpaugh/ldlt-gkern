#!/usr/bin/env python3
"""Stdlib unittest suite for experiments/tools/run_manifest.py."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[1] / "tools"
SCHEMA_PATH = Path(__file__).resolve().parents[1] / "manifest.schema.json"
TOOL_PATH = TOOLS_DIR / "run_manifest.py"
sys.path.insert(0, str(TOOLS_DIR))

import run_manifest as rm  # noqa: E402


def run_cli(*args, cwd=None):
    return subprocess.run(
        [sys.executable, str(TOOL_PATH)] + list(args),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
        cwd=cwd,
    )


def git(repo, *args):
    subprocess.run(
        ["git", "-C", str(repo), "-c", "user.name=Test", "-c", "user.email=test@example.invalid"] + list(args),
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def init_git_repo(path):
    git(path, "init", "-q")
    (Path(path) / "a.txt").write_text("hello\n", encoding="utf-8")
    git(path, "add", "a.txt")
    git(path, "commit", "-q", "-m", "init")
    return subprocess.run(
        ["git", "-C", str(path), "rev-parse", "HEAD"],
        check=True, stdout=subprocess.PIPE, universal_newlines=True,
    ).stdout.strip()


class ConfigHashingTests(unittest.TestCase):
    def test_canonical_hash_ignores_key_order_and_whitespace(self):
        a = {"b": [1, 2, {"z": "é"}], "a": True}
        b = {"a": True, "b": [1, 2, {"z": "é"}]}
        self.assertEqual(rm.canonical_json_sha256(a), rm.canonical_json_sha256(b))
        self.assertEqual(len(rm.canonical_json_sha256(a)), 64)

    def test_canonical_hash_changes_with_value(self):
        self.assertNotEqual(
            rm.canonical_json_sha256({"temperature": 0}),
            rm.canonical_json_sha256({"temperature": 0.1}),
        )

    def test_file_raw_and_canonical_hash_differ_only_for_formatting(self):
        with tempfile.TemporaryDirectory() as td:
            p1 = os.path.join(td, "a.json")
            p2 = os.path.join(td, "b.json")
            Path(p1).write_text('{"a": 1, "b": 2}\n', encoding="utf-8")
            Path(p2).write_text('{\n  "b":2,\n  "a":1\n}', encoding="utf-8")
            h1 = rm.hash_config_file(p1)
            h2 = rm.hash_config_file(p2)
            self.assertNotEqual(h1["raw_sha256"], h2["raw_sha256"])
            self.assertEqual(h1["canonical_sha256"], h2["canonical_sha256"])
            self.assertEqual(h1["raw_sha256"], rm.sha256_file(p1))

    def test_rejects_non_finite_and_duplicate_keys(self):
        with self.assertRaises(rm.ManifestError):
            rm.canonical_json_sha256({"x": float("nan")})
        with self.assertRaises(rm.ManifestError):
            rm.json_loads_strict('{"x": NaN}')
        with self.assertRaises(rm.ManifestError):
            rm.json_loads_strict('{"x": 1, "x": 2}')
        with self.assertRaises(rm.ManifestError):
            rm.json_loads_strict("{not json secretvalue")


class ArtifactTests(unittest.TestCase):
    def test_capture_artifacts_and_tree_hash(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "artifacts"
            (root / "sub").mkdir(parents=True)
            (root / "b.txt").write_bytes(b"bbb")
            (root / "sub" / "a.txt").write_bytes(b"a")
            os.symlink("b.txt", str(root / "link"))
            entries = rm.capture_artifacts(str(root))
            self.assertEqual([e["path"] for e in entries], ["b.txt", "link", "sub/a.txt"])
            by_path = {e["path"]: e for e in entries}
            self.assertEqual(by_path["b.txt"]["sha256"], rm.sha256_bytes(b"bbb"))
            self.assertEqual(by_path["b.txt"]["size"], 3)
            self.assertEqual(by_path["link"]["type"], "symlink")
            self.assertEqual(by_path["link"]["target"], "b.txt")
            self.assertEqual(by_path["link"]["sha256"], rm.sha256_bytes(b"b.txt"))
            tree = rm.hash_tree(str(root))
            self.assertEqual(tree["file_count"], 3)
            self.assertEqual(tree["total_size"], 3 + len(b"b.txt") + 1)

    def test_tree_hash_is_order_independent(self):
        with tempfile.TemporaryDirectory() as td:
            r1 = Path(td) / "r1"
            r2 = Path(td) / "r2"
            r1.mkdir()
            r2.mkdir()
            (r1 / "x").mkdir()
            (r1 / "x" / "y.txt").write_bytes(b"y")
            (r1 / "z.txt").write_bytes(b"z")
            (r2 / "z.txt").write_bytes(b"z")
            (r2 / "x").mkdir()
            (r2 / "x" / "y.txt").write_bytes(b"y")
            self.assertEqual(rm.hash_tree(str(r1))["sha256"], rm.hash_tree(str(r2))["sha256"])
            (r2 / "z.txt").write_bytes(b"changed")
            self.assertNotEqual(rm.hash_tree(str(r1))["sha256"], rm.hash_tree(str(r2))["sha256"])

    def test_empty_tree_and_missing_directory(self):
        with tempfile.TemporaryDirectory() as td:
            self.assertEqual(rm.capture_artifacts(td), [])
            tree = rm.hash_tree(td)
            self.assertEqual(tree["sha256"], rm.sha256_bytes(b""))
            self.assertEqual(tree["file_count"], 0)
            with self.assertRaises(rm.ManifestError):
                rm.capture_artifacts(os.path.join(td, "missing"))

    def test_hash_file_entry(self):
        with tempfile.TemporaryDirectory() as td:
            p = os.path.join(td, "f")
            Path(p).write_bytes(b"abc")
            entry = rm.hash_file_entry(p)
            self.assertEqual(entry["sha256"], rm.sha256_bytes(b"abc"))
            with self.assertRaises(rm.ManifestError):
                rm.hash_file_entry(td)

    def test_capture_artifact_sources_with_prefixes(self):
        with tempfile.TemporaryDirectory() as td:
            d = Path(td) / "logs"
            d.mkdir()
            (d / "b.txt").write_bytes(b"b")
            (d / "a.txt").write_bytes(b"a")
            f = Path(td) / "baseline.json"
            f.write_text('{"ok": true}\n', encoding="utf-8")
            entries = rm.capture_artifact_sources([
                (str(d), "run/logs"),
                (str(f), "run"),
                (str(f), "other/run"),
            ])
            self.assertEqual(
                [e["path"] for e in entries],
                ["other/run/baseline.json", "run/baseline.json", "run/logs/a.txt", "run/logs/b.txt"],
            )
            self.assertEqual(entries[0]["sha256"], rm.sha256_bytes(f.read_bytes()))
            with self.assertRaises(rm.ManifestError):
                rm.capture_artifact_sources([(str(f), "run"), (str(f), "run")])
            with self.assertRaises(rm.ManifestError):
                rm.capture_artifact_sources([(str(f), "../escape")])
            with self.assertRaises(rm.ManifestError):
                rm.capture_artifact_sources([(str(f), "/absolute")])
            with self.assertRaises(rm.ManifestError):
                rm.capture_artifact_sources([(str(Path(td) / "missing"), "")])


class GitStateTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("git"), "git not installed")
    def test_missing_repo_and_non_repo_are_honest(self):
        with tempfile.TemporaryDirectory() as td:
            missing = rm.git_info(os.path.join(td, "nope"))
            self.assertFalse(missing["available"])
            self.assertIsNone(missing["sha"])
            self.assertIsNone(missing["dirty"])
            self.assertTrue(missing["error"])
            self.assertFalse(rm.git_info(td)["available"])

    @unittest.skipUnless(shutil.which("git"), "git not installed")
    def test_clean_and_dirty_repo(self):
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td) / "repo"
            repo.mkdir()
            sha = init_git_repo(repo)
            clean = rm.git_info(str(repo))
            self.assertTrue(clean["available"])
            self.assertEqual(clean["sha"], sha)
            self.assertFalse(clean["dirty"])
            self.assertEqual(clean["status_count"], 0)
            (repo / "a.txt").write_text("modified\n", encoding="utf-8")
            dirty = rm.git_info(str(repo))
            self.assertTrue(dirty["available"])
            self.assertTrue(dirty["dirty"])
            self.assertGreaterEqual(dirty["status_count"], 1)

    @unittest.skipUnless(shutil.which("git"), "git not installed")
    def test_uninitialized_submodule_does_not_walk_up_to_parent(self):
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td) / "repo"
            repo.mkdir()
            init_git_repo(repo)
            sub = repo / "grounded-kernel"
            sub.mkdir()
            info = rm.collect_git_info(str(repo), "grounded-kernel")
            self.assertTrue(info["parent"]["available"])
            self.assertFalse(info["submodule"]["available"])
            self.assertIsNone(info["submodule"]["sha"])
            self.assertEqual(info["submodule"]["path"], "grounded-kernel")
            self.assertTrue(info["submodule"]["error"])

    @unittest.skipUnless(shutil.which("git"), "git not installed")
    def test_missing_submodule_path(self):
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td) / "repo"
            repo.mkdir()
            init_git_repo(repo)
            info = rm.collect_git_info(str(repo), "does-not-exist")
            self.assertFalse(info["submodule"]["available"])


class ManifestTests(unittest.TestCase):
    def make_inputs(self, td, status="success", metrics=None, notes=""):
        cfg = Path(td) / "config.json"
        cfg.write_text(json.dumps({"model": {"id": "m1"}, "temperature": 0}), encoding="utf-8")
        ev = Path(td) / "eval.jsonl"
        ev.write_text('{"task_id": "t1"}\n', encoding="utf-8")
        return {
            "run_id": "run-001",
            "experiment_id": "exp-baseline",
            "phase": "phase0",
            "status": status,
            "config_path": str(cfg),
            "eval_task_set_id": "dev-v1",
            "eval_task_set_sha256": rm.sha256_file(str(ev)),
            "eval_path": str(ev),
            "model_id": "model-a",
            "endpoint_base_url": "http://127.0.0.1:8080/v1",
            "decoding_params": {"temperature": 0, "max_tokens": 256},
            "metrics": metrics if metrics is not None else {
                "task_success_rate": 0.75,
                "wrong_claim_rate": 0.0,
                "abstention_correctness": 1.0,
                "tokens": {"input": 10, "output": 20},
                "wall_time_s": 1.25,
                "cost_usd": 0.0,
            },
            "notes": notes,
            "git_parent": rm._unavailable_git("test parent unavailable"),
            "git_submodule": dict(rm._unavailable_git("test submodule unavailable"), path="grounded-kernel"),
        }

    def test_build_validate_write_and_immutability(self):
        with tempfile.TemporaryDirectory() as td:
            art = Path(td) / "artifacts"
            art.mkdir()
            (art / "transcript.jsonl").write_text('{"ok": true}\n', encoding="utf-8")
            kwargs = self.make_inputs(td)
            kwargs["artifacts_root"] = str(art)
            manifest = rm.build_manifest(**kwargs)
            self.assertEqual(rm.validate_manifest(manifest), [])
            self.assertEqual(manifest["schema_version"], rm.SCHEMA_VERSION)
            self.assertEqual(len(manifest["artifacts"]), 1)
            self.assertEqual(manifest["config"]["sha256"], rm.sha256_file(kwargs["config_path"]))
            self.assertEqual(manifest["prompt_config"]["source"], "config")
            self.assertTrue(manifest["timestamps"]["end_utc"].endswith("Z"))
            self.assertEqual(rm.validate_manifest_file.__name__, "validate_manifest_file")

            out = Path(td) / "runs" / "run-001" / "manifest.json"
            digest = rm.write_manifest(manifest, str(out))
            self.assertEqual(digest, rm.sha256_file(str(out)))
            self.assertEqual(rm.validate_manifest_file(str(out)), [])
            # Immutability: existing manifest is never overwritten.
            original = out.read_bytes()
            with self.assertRaises(rm.ManifestError):
                rm.write_manifest(manifest, str(out))
            self.assertEqual(out.read_bytes(), original)

    def test_schema_file_is_valid_json(self):
        schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
        self.assertEqual(schema["$schema"], "https://json-schema.org/draft/2020-12/schema")
        self.assertEqual(schema["properties"]["schema_version"]["const"], rm.SCHEMA_VERSION)
        for field in ("run_id", "experiment_id", "phase", "status", "timestamps", "git",
                      "provenance", "config", "eval", "model", "prompt_config", "outcome",
                      "metrics", "artifacts"):
            self.assertIn(field, schema["required"])

    def test_invalid_manifest_not_written(self):
        with tempfile.TemporaryDirectory() as td:
            manifest = rm.build_manifest(**self.make_inputs(td))
            manifest["status"] = "made-up"
            out = Path(td) / "manifest.json"
            with self.assertRaises(rm.ManifestError):
                rm.write_manifest(manifest, str(out))
            self.assertFalse(out.exists())

    def test_secret_like_keys_and_values_rejected_without_leaking(self):
        with tempfile.TemporaryDirectory() as td:
            kwargs = self.make_inputs(td)
            kwargs["metrics"] = {"task_success_rate": 1.0, "api_key": "hunter2-value"}
            with self.assertRaises(rm.ManifestError) as ctx:
                rm.build_manifest(**kwargs)
            msg = str(ctx.exception)
            self.assertIn("secret-like key", msg)
            self.assertNotIn("hunter2-value", msg)

            manifest = {
                "schema_version": rm.SCHEMA_VERSION,
                "run_id": "r1", "experiment_id": "e1", "phase": "p0", "status": "success",
                "timestamps": {"start_utc": rm.utc_now_iso(), "end_utc": rm.utc_now_iso(),
                               "created_utc": rm.utc_now_iso()},
                "git": {
                    "parent": rm._unavailable_git("x"),
                    "submodule": dict(rm._unavailable_git("x"), path="grounded-kernel"),
                },
                "provenance": {
                    "harness_version": "x", "adapter": {"name": "a", "version": "1", "sha256": None},
                    "runtime": {"name": "python", "version": "3.9", "sha256": None},
                    "permission_policy": {}, "sandbox": {},
                },
                "config": {"path": "", "sha256": "0" * 64, "canonical_sha256": "0" * 64},
                "eval": {"task_set_id": "dev", "sha256": "0" * 64},
                "model": {"model_id": "m", "endpoint_base_url": "", "decoding_params": {}},
                "prompt_config": {"sha256": "0" * 64, "source": "config"},
                "outcome": {"terminal_diagnostics": {"message": "Bearer abcdefghijklmnop"}},
                "metrics": {}, "artifacts": [],
            }
            errors = rm.validate_manifest(manifest)
            joined = "\n".join(errors)
            self.assertIn("secret-like value", joined)
            self.assertNotIn("abcdefghijklmnop", joined)

    def test_allowed_token_metric_keys(self):
        with tempfile.TemporaryDirectory() as td:
            metrics = {"tokens_total": 5, "input_tokens": 2, "max_tokens": 100, "token_count": 3}
            manifest = rm.build_manifest(**self.make_inputs(td, metrics=metrics))
            self.assertEqual(manifest["metrics"]["tokens_total"], 5)

    def test_validation_failures(self):
        with tempfile.TemporaryDirectory() as td:
            base = rm.build_manifest(**self.make_inputs(td))

            def mutate(fn):
                m = json.loads(json.dumps(base))
                fn(m)
                return rm.validate_manifest(m)

            self.assertTrue(any("required" in e for e in mutate(lambda m: m.pop("run_id"))))
            self.assertTrue(any("status" in e for e in mutate(lambda m: m.update(status="bogus"))))
            self.assertTrue(any("end_utc" in e for e in mutate(
                lambda m: m["timestamps"].update(end_utc="2000-01-01T00:00:00Z"))))
            self.assertTrue(any("git.parent.sha" in e for e in mutate(
                lambda m: m["git"]["parent"].update(available=True, sha="xyz", dirty=False, status_count=0, error=None))))
            self.assertTrue(any("userinfo" in e for e in mutate(
                lambda m: m["model"].update(endpoint_base_url="http://user:pass@host/v1"))))
            self.assertTrue(any("query" in e for e in mutate(
                lambda m: m["model"].update(endpoint_base_url="http://host/v1?x=1"))))
            self.assertTrue(any("unexpected top-level" in e for e in mutate(lambda m: m.update(extra=1))))
            self.assertTrue(any("artifacts[0].path" in e for e in mutate(
                lambda m: m["artifacts"].append(
                    {"path": "../escape", "type": "file", "size": 1, "sha256": "0" * 64}))))
            self.assertTrue(any("unavailable" in e for e in mutate(
                lambda m: m["git"]["parent"].update(sha="a" * 40))))

    def test_build_with_artifact_sources(self):
        with tempfile.TemporaryDirectory() as td:
            extra = Path(td) / "extra.txt"
            extra.write_text("evidence\n", encoding="utf-8")
            kwargs = self.make_inputs(td)
            kwargs["artifact_sources"] = [(str(extra), "evidence"), (kwargs["config_path"], "evidence")]
            manifest = rm.build_manifest(**kwargs)
            self.assertEqual(rm.validate_manifest(manifest), [])
            self.assertEqual(
                [a["path"] for a in manifest["artifacts"]],
                ["evidence/config.json", "evidence/extra.txt"],
            )

    def test_prompt_config_and_config_object(self):
        with tempfile.TemporaryDirectory() as td:
            kwargs = self.make_inputs(td)
            kwargs.pop("config_path")
            kwargs["config"] = {"b": 1, "a": 2}
            kwargs["prompt_config"] = {"template": "hi"}
            manifest = rm.build_manifest(**kwargs)
            self.assertEqual(rm.validate_manifest(manifest), [])
            self.assertEqual(manifest["config"]["path"], "")
            self.assertEqual(manifest["config"]["sha256"], manifest["config"]["canonical_sha256"])
            self.assertEqual(manifest["prompt_config"]["source"], "inline")
            self.assertEqual(manifest["prompt_config"]["sha256"],
                             rm.canonical_json_sha256({"template": "hi"}))

    def test_missing_git_allowed_in_manifest(self):
        with tempfile.TemporaryDirectory() as td:
            kwargs = self.make_inputs(td)
            kwargs["parent_repo"] = os.path.join(td, "not-a-repo")
            kwargs.pop("git_parent")
            kwargs.pop("git_submodule")
            manifest = rm.build_manifest(**kwargs)
            self.assertFalse(manifest["git"]["parent"]["available"])
            self.assertFalse(manifest["git"]["submodule"]["available"])
            self.assertEqual(rm.validate_manifest(manifest), [])

    @unittest.skipUnless(shutil.which("git"), "git not installed")
    def test_dirty_git_recorded_honestly(self):
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td) / "repo"
            repo.mkdir()
            init_git_repo(repo)
            (repo / "a.txt").write_text("dirty\n", encoding="utf-8")
            kwargs = self.make_inputs(td)
            kwargs.pop("git_parent")
            kwargs.pop("git_submodule")
            kwargs["parent_repo"] = str(repo)
            kwargs["submodule_rel"] = "missing-sub"
            manifest = rm.build_manifest(**kwargs)
            self.assertTrue(manifest["git"]["parent"]["available"])
            self.assertTrue(manifest["git"]["parent"]["dirty"])
            self.assertFalse(manifest["git"]["submodule"]["available"])
            self.assertEqual(rm.validate_manifest(manifest), [])

    def test_row_from_manifest_extracts_and_sanitizes(self):
        with tempfile.TemporaryDirectory() as td:
            kwargs = self.make_inputs(td, notes="line1\nline2\tend")
            manifest = rm.build_manifest(**kwargs)
            row = rm.row_from_manifest(
                manifest, "experiments/runs/x/manifest.json", "a" * 64,
                notes="line1\nline2\tend",
            )
            self.assertEqual(set(row), set(rm.LEDGER_COLUMNS))
            self.assertEqual(row["tokens_total"], "30")
            self.assertEqual(row["task_success_rate"], "0.75")
            self.assertEqual(row["commit"], "unavailable")
            self.assertEqual(row["manifest_sha256"], "a" * 64)
            self.assertEqual(row["notes"], "line1 line2 end")
            # wall_time_ms fallback
            kwargs2 = self.make_inputs(td, metrics={"wall_time_ms": 1500, "tokens_total": 7})
            manifest2 = rm.build_manifest(**kwargs2)
            row2 = rm.row_from_manifest(manifest2, "m.json", "b" * 64)
            self.assertEqual(row2["wall_time_s"], "1.5")
            self.assertEqual(row2["tokens_total"], "7")


class LedgerTests(unittest.TestCase):
    def make_manifest(self, td, run_id="run-001", notes="note"):
        cfg = Path(td) / "config.json"
        cfg.write_text('{"x": 1}', encoding="utf-8")
        return rm.build_manifest(
            run_id=run_id,
            experiment_id="exp-1",
            phase="phase0",
            status="success",
            config_path=str(cfg),
            eval_task_set_id="dev",
            eval_task_set_sha256="e" * 64,
            model_id="model-a",
            metrics={"task_success_rate": 0.5, "wrong_claim_rate": 0.1, "tokens_total": 42,
                     "wall_time_s": 2.0, "cost_usd": 0.01},
            notes=notes,
            git_parent=rm._unavailable_git("test"),
            git_submodule=dict(rm._unavailable_git("test"), path="grounded-kernel"),
        )

    def test_init_and_append_append_only(self):
        with tempfile.TemporaryDirectory() as td:
            ledger = Path(td) / "results.tsv"
            rm.init_ledger(str(ledger))
            self.assertEqual(ledger.read_text(encoding="utf-8"), rm.LEDGER_HEADER + "\n")
            self.assertEqual(rm.validate_ledger(str(ledger)), [])
            manifest = self.make_manifest(td)
            row = rm.row_from_manifest(manifest, "runs/r1/manifest.json", "f" * 64, notes="ok")
            rm.append_result_row(str(ledger), row)
            before = ledger.read_bytes()
            self.assertEqual(rm.validate_ledger(str(ledger)), [])
            lines = before.decode("utf-8").splitlines()
            self.assertEqual(len(lines), 2)
            self.assertEqual(len(lines[1].split("\t")), len(rm.LEDGER_COLUMNS))
            parsed = dict(zip(rm.LEDGER_COLUMNS, lines[1].split("\t")))
            self.assertEqual(parsed["run_id"], "run-001")
            self.assertEqual(parsed["task_success_rate"], "0.5")
            self.assertEqual(parsed["wrong_claim_rate"], "0.1")
            self.assertEqual(parsed["tokens_total"], "42")
            # Duplicate run_id rejected and existing bytes untouched.
            with self.assertRaises(rm.ManifestError):
                rm.append_result_row(str(ledger), row)
            self.assertEqual(ledger.read_bytes(), before)
            # Second run appends strictly at end.
            manifest2 = self.make_manifest(td, run_id="run-002")
            row2 = rm.row_from_manifest(manifest2, "runs/r2/manifest.json", "1" * 64)
            rm.append_result_row(str(ledger), row2)
            after = ledger.read_bytes()
            self.assertTrue(after.startswith(before))
            self.assertEqual(len(after.decode("utf-8").splitlines()), 3)
            # init_ledger on existing valid ledger is a no-op (never rewrites).
            rm.init_ledger(str(ledger))
            self.assertEqual(ledger.read_bytes(), after)

    def test_header_enforced_and_invalid_ledger_not_overwritten(self):
        with tempfile.TemporaryDirectory() as td:
            bad = Path(td) / "bad.tsv"
            original = "wrong\theader\n"
            bad.write_text(original, encoding="utf-8")
            self.assertTrue(rm.validate_ledger(str(bad)))
            with self.assertRaises(rm.ManifestError):
                rm.init_ledger(str(bad))
            self.assertEqual(bad.read_text(encoding="utf-8"), original)
            row = rm.row_from_manifest(self.make_manifest(td), "m", "a" * 64)
            with self.assertRaises(rm.ManifestError):
                rm.append_result_row(str(bad), row)
            self.assertEqual(bad.read_text(encoding="utf-8"), original)

    def test_malformed_rows_and_missing_newline_fail(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "results.tsv"
            p.write_text(rm.LEDGER_HEADER + "\nonly\tthree\tcols\n", encoding="utf-8")
            self.assertTrue(any("columns" in e for e in rm.validate_ledger(str(p))))
            p.write_text(rm.LEDGER_HEADER + "\n", encoding="utf-8")
            self.assertEqual(rm.validate_ledger(str(p)), [])
            p.write_text(rm.LEDGER_HEADER, encoding="utf-8")
            self.assertTrue(any("newline" in e for e in rm.validate_ledger(str(p))))
            p.write_text(rm.LEDGER_HEADER + "\n\n", encoding="utf-8")
            self.assertTrue(any("blank" in e for e in rm.validate_ledger(str(p))))

    def test_row_validation_and_secret_rejection(self):
        with tempfile.TemporaryDirectory() as td:
            manifest = self.make_manifest(td)
            row = rm.row_from_manifest(manifest, "m", "a" * 64)
            missing = dict(row)
            missing.pop("notes")
            with self.assertRaises(rm.ManifestError):
                rm.append_result_row(str(Path(td) / "l.tsv"), missing)
            extra = dict(row)
            extra["extra"] = "x"
            with self.assertRaises(rm.ManifestError):
                rm.append_result_row(str(Path(td) / "l.tsv"), extra)
            bad_id = dict(row, run_id="bad id")
            with self.assertRaises(rm.ManifestError):
                rm.append_result_row(str(Path(td) / "l.tsv"), bad_id)
            bad_ctl = dict(row, verdict="line\nbreak")
            with self.assertRaises(rm.ManifestError):
                rm.append_result_row(str(Path(td) / "l.tsv"), bad_ctl)
            secret = "sk-ledgersecret1234567890abcdef"
            secret_row = dict(row, notes="oops " + secret)
            with self.assertRaises(rm.ManifestError) as ctx:
                rm.append_result_row(str(Path(td) / "l.tsv"), secret_row)
            self.assertNotIn(secret, str(ctx.exception))
            self.assertFalse((Path(td) / "l.tsv").exists())


class CliTests(unittest.TestCase):
    def write_fixture(self, td):
        cfg = Path(td) / "config.json"
        cfg.write_text('{"model": {"id": "m1"}, "seed": 7}\n', encoding="utf-8")
        ev = Path(td) / "eval.jsonl"
        ev.write_text('{"task_id": "t1"}\n', encoding="utf-8")
        art = Path(td) / "artifacts"
        art.mkdir()
        (art / "raw.json").write_text('{"done": true}\n', encoding="utf-8")
        return cfg, ev, art

    def create_args(self, td, cfg, ev, art, out, ledger=None, run_id="cli-run-1", metrics=None):
        args = [
            "create-manifest",
            "--run-id", run_id,
            "--experiment-id", "exp-cli",
            "--phase", "phase0",
            "--status", "success",
            "--config", str(cfg),
            "--eval-set-id", "dev-v1",
            "--eval-set-path", str(ev),
            "--model-id", "model-a",
            "--endpoint-base-url", "http://127.0.0.1:8080/v1",
            "--decoding-params-json", '{"temperature": 0}',
            "--metrics-json", json.dumps(metrics or {"task_success_rate": 1.0, "tokens_total": 12}),
            "--artifacts", str(art),
            "--artifact-source", str(cfg) + "=evidence",
            "--parent-repo", str(td),
            "--out", str(out),
            "--notes", "smoke test",
        ]
        if ledger:
            args += ["--ledger", str(ledger)]
        return args

    def test_help_and_version(self):
        res = run_cli("--help")
        self.assertEqual(res.returncode, 0)
        self.assertIn("create-manifest", res.stdout)
        self.assertIn("validate-manifest", res.stdout)
        self.assertEqual(run_cli("version").stdout.strip(), rm.HARNESS_VERSION)

    def test_create_validate_append_and_failure_paths(self):
        with tempfile.TemporaryDirectory() as td:
            cfg, ev, art = self.write_fixture(td)
            out = Path(td) / "runs" / "r1" / "manifest.json"
            ledger = Path(td) / "results.tsv"
            res = run_cli(*self.create_args(td, cfg, ev, art, out, ledger=ledger))
            self.assertEqual(res.returncode, 0, res.stderr)
            summary = json.loads(res.stdout)
            self.assertEqual(summary["manifest_path"], str(out))
            self.assertEqual(summary["manifest_sha256"], rm.sha256_file(str(out)))
            self.assertEqual(run_cli("validate-manifest", str(out)).returncode, 0)
            self.assertEqual(run_cli("validate-ledger", str(ledger)).returncode, 0)
            manifest_doc = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(
                [a["path"] for a in manifest_doc["artifacts"]],
                ["evidence/config.json", "raw.json"],
            )
            lines = ledger.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), 2)
            row = dict(zip(rm.LEDGER_COLUMNS, lines[1].split("\t")))
            self.assertEqual(row["run_id"], "cli-run-1")
            self.assertEqual(row["manifest_sha256"], summary["manifest_sha256"])
            self.assertEqual(row["phase"], "phase0")

            # Refuse overwrite of existing manifest.
            original = out.read_bytes()
            res2 = run_cli(*self.create_args(td, cfg, ev, art, out, ledger=ledger, run_id="cli-run-2"))
            self.assertNotEqual(res2.returncode, 0)
            self.assertIn("overwrite", res2.stderr)
            self.assertEqual(out.read_bytes(), original)

            # Duplicate run_id rejected before writing a new manifest.
            out2 = Path(td) / "runs" / "r2" / "manifest.json"
            res3 = run_cli(*self.create_args(td, cfg, ev, art, out2, ledger=ledger, run_id="cli-run-1"))
            self.assertNotEqual(res3.returncode, 0)
            self.assertFalse(out2.exists())

            # Secret-like metrics rejected, value not echoed, no manifest/ledger changes.
            out3 = Path(td) / "runs" / "r3" / "manifest.json"
            secret = "sk-clisecret1234567890abcdef"
            res4 = run_cli(*self.create_args(
                td, cfg, ev, art, out3, ledger=ledger, run_id="cli-run-3",
                metrics={"api_key": "should-not-print-this"},
            ))
            self.assertNotEqual(res4.returncode, 0)
            self.assertNotIn("should-not-print-this", res4.stderr + res4.stdout)
            self.assertFalse(out3.exists())
            res5 = run_cli(*self.create_args(
                td, cfg, ev, art, out3, ledger=ledger, run_id="cli-run-4",
                metrics={"task_success_rate": 1.0, "notes_field": secret},
            ))
            self.assertNotEqual(res5.returncode, 0)
            self.assertNotIn(secret, res5.stderr + res5.stdout)
            self.assertFalse(out3.exists())

    def test_validate_manifest_failure_exit_code(self):
        with tempfile.TemporaryDirectory() as td:
            bad = Path(td) / "bad.json"
            bad.write_text('{"schema_version": "1.0.0"}\n', encoding="utf-8")
            res = run_cli("validate-manifest", str(bad))
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("error:", res.stderr)

    def test_hash_and_git_cli(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "c.json"
            p.write_text('{"b": 2, "a": 1}', encoding="utf-8")
            res = run_cli("hash-config", str(p))
            self.assertEqual(res.returncode, 0)
            out = json.loads(res.stdout)
            self.assertEqual(out[0]["canonical_sha256"], rm.canonical_json_sha256({"a": 1, "b": 2}))
            res_tree = run_cli("hash-tree", td)
            self.assertEqual(res_tree.returncode, 0)
            self.assertIn("sha256", json.loads(res_tree.stdout))
            res_git = run_cli("git-info", "--repo", td, "--submodule", "nope")
            self.assertEqual(res_git.returncode, 0)
            self.assertFalse(json.loads(res_git.stdout)["parent"]["available"])


if __name__ == "__main__":
    unittest.main()
