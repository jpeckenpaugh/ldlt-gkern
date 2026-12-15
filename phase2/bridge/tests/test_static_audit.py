"""Static AST audit: no direct process execution in plugin_host or in-scope plugins."""

from __future__ import annotations

import ast
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[3]
PLUGIN_HOST = REPO_ROOT / "phase2" / "bridge" / "plugin_host.py"
PLUGINS = [
    REPO_ROOT / "grounded-kernel" / "src" / "grounded_kernel" / "plugins" / f"{name}.py"
    for name in ("gitops", "repomap", "ci")
]

FORBIDDEN_MODULES = {"subprocess", "pty", "multiprocessing", "popen2", "commands"}
FORBIDDEN_OS_ATTRS = {
    "system",
    "popen",
    "spawnl",
    "spawnle",
    "spawnlp",
    "spawnlpe",
    "spawnv",
    "spawnve",
    "spawnvp",
    "spawnvpe",
    "posix_spawn",
    "posix_spawnp",
    "execl",
    "execle",
    "execlp",
    "execlpe",
    "execv",
    "execve",
    "execvp",
    "execvpe",
    "fork",
    "forkpty",
}


def audit_source(path: Path) -> list[str]:
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    problems = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.split(".")[0]
                if root in FORBIDDEN_MODULES:
                    problems.append(
                        f"{path.name}:{node.lineno} imports forbidden module {alias.name}"
                    )
        elif isinstance(node, ast.ImportFrom):
            module = node.module or ""
            root = module.split(".")[0]
            if root in FORBIDDEN_MODULES:
                problems.append(
                    f"{path.name}:{node.lineno} imports from forbidden module {module}"
                )
            if module == "os" or root == "os":
                for alias in node.names:
                    if alias.name in FORBIDDEN_OS_ATTRS:
                        problems.append(
                            f"{path.name}:{node.lineno} imports os.{alias.name}"
                        )
        elif isinstance(node, ast.Attribute):
            # Catch os.system / os.popen / os.spawn* / os.exec* / os.fork etc.
            if node.attr in FORBIDDEN_OS_ATTRS:
                problems.append(
                    f"{path.name}:{node.lineno} references forbidden attribute .{node.attr}"
                )
        elif isinstance(node, ast.Call):
            func = node.func
            if isinstance(func, ast.Name) and func.id in FORBIDDEN_OS_ATTRS:
                problems.append(
                    f"{path.name}:{node.lineno} calls forbidden function {func.id}"
                )
            elif isinstance(func, ast.Name) and func.id == "getattr":
                pass
    return problems


class StaticAuditTests(unittest.TestCase):
    def test_plugin_host_has_no_direct_process_execution(self):
        problems = audit_source(PLUGIN_HOST)
        self.assertEqual(problems, [])

    def test_in_scope_real_plugins_route_commands_only_through_ctx_run(self):
        for path in PLUGINS:
            self.assertTrue(path.is_file(), f"missing real plugin {path}")
            problems = audit_source(path)
            self.assertEqual(problems, [], f"{path}: {problems}")

    def test_plugin_host_imports_real_grounded_kernel_package(self):
        source = PLUGIN_HOST.read_text(encoding="utf-8")
        self.assertIn("from grounded_kernel.errors import KernelError", source)
        self.assertIn(
            "from grounded_kernel.receipts import CommandReceipt", source
        )
        self.assertIn("import grounded_kernel.plugins", source)
        self.assertIn("_PLUGIN_REGISTRY", source)

    def test_no_copied_plugin_sources_under_bridge(self):
        bridge_dir = REPO_ROOT / "phase2" / "bridge"
        for name in ("gitops.py", "repomap.py", "ci.py"):
            self.assertFalse((bridge_dir / name).exists())
        source = PLUGIN_HOST.read_text(encoding="utf-8")
        for marker in (
            "def git_status",
            "def git_diff",
            "def git_log",
            "def map_repo",
            "def _extract_test_counts",
        ):
            self.assertNotIn(marker, source)


if __name__ == "__main__":
    unittest.main()
