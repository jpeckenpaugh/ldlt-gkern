#!/usr/bin/env python3
"""Plugin-host boundary audit (stdlib only).

Checks README §4 gate 7:
  * phase2/bridge/plugin_host.py imports the real grounded_kernel package
    (including grounded_kernel.plugins) from grounded-kernel/src;
  * no copied plugin source modules exist under phase2/bridge/;
  * plugin_host.py and the in-scope real plugin modules (gitops, repomap, ci)
    contain no direct process-spawn API imports/calls;
  * plugin_host.py writes protocol frames only from its protocol sender
    (`_send_message`), never prints diagnostics to stdout.

Exit codes: 0 pass, 1 audit failure, 2 missing input.
"""

from __future__ import annotations

import argparse
import ast
import sys
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
PLUGIN_HOST = REPO_ROOT / "phase2" / "bridge" / "plugin_host.py"
PLUGINS_DIR = REPO_ROOT / "grounded-kernel" / "src" / "grounded_kernel" / "plugins"
BRIDGE_DIR = REPO_ROOT / "phase2" / "bridge"
IN_SCOPE_PLUGINS = ("gitops", "repomap", "ci")

FORBIDDEN_IMPORTS = {
    "subprocess",
    "pty",
    "multiprocessing",
    "popen2",
    "commands",
}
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
    "fork",
    "forkpty",
    "execv",
    "execve",
    "execvp",
    "execvpe",
    "execl",
    "execle",
    "execlp",
    "execlpe",
}


def _call_name(node: ast.Call) -> Tuple[Optional[str], Optional[str]]:
    func = node.func
    if isinstance(func, ast.Name):
        return func.id, None
    if isinstance(func, ast.Attribute) and isinstance(func.value, ast.Name):
        return func.attr, func.value.id
    return None, None


def _walk_with_function(node: ast.AST, func_name: Optional[str] = None):
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
        func_name = node.name
    yield node, func_name
    for child in ast.iter_child_nodes(node):
        yield from _walk_with_function(child, func_name)


def audit_plugin_host(path: Path, errors: List[str]) -> List[str]:
    notes: List[str] = []
    try:
        text = path.read_text(encoding="utf-8")
        tree = ast.parse(text, filename=str(path))
    except Exception as exc:
        errors.append(f"cannot parse {path}: {exc}")
        return notes

    imports_grounded = False
    imports_plugins = False
    for node, _fn in _walk_with_function(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                root = alias.name.split(".")[0]
                if root in FORBIDDEN_IMPORTS:
                    errors.append(f"plugin_host.py imports forbidden module {alias.name!r}")
                if alias.name == "grounded_kernel" or alias.name.startswith("grounded_kernel."):
                    imports_grounded = True
                if alias.name == "grounded_kernel.plugins" or alias.name.startswith("grounded_kernel.plugins."):
                    imports_plugins = True
        elif isinstance(node, ast.ImportFrom):
            module = node.module or ""
            root = module.split(".")[0]
            if root in FORBIDDEN_IMPORTS or module == "os" and any(
                a.name in FORBIDDEN_OS_ATTRS for a in node.names
            ):
                errors.append(f"plugin_host.py imports forbidden API from {module!r}")
            if module == "grounded_kernel" or module.startswith("grounded_kernel."):
                imports_grounded = True
            if module == "grounded_kernel.plugins" or module.startswith("grounded_kernel.plugins."):
                imports_plugins = True
                if any(a.name == "_PLUGIN_REGISTRY" for a in node.names):
                    imports_plugins = True
        elif isinstance(node, ast.Attribute):
            if (
                isinstance(node.value, ast.Name)
                and node.value.id == "os"
                and node.attr in FORBIDDEN_OS_ATTRS
            ):
                errors.append(f"plugin_host.py references forbidden os.{node.attr}")
        elif isinstance(node, ast.Call):
            name, owner = _call_name(node)
            if owner == "os" and name in FORBIDDEN_OS_ATTRS:
                errors.append(f"plugin_host.py calls forbidden os.{name}()")
            if isinstance(node.func, ast.Name) and node.func.id in {
                "posix_spawn",
                "posix_spawnp",
            }:
                errors.append(f"plugin_host.py calls forbidden {node.func.id}()")
            if isinstance(node.func, ast.Name) and node.func.id == "print":
                # print(..., file=sys.stderr) is allowed; stdout print is not.
                file_kw = None
                for kw in node.keywords:
                    if kw.arg == "file":
                        file_kw = kw.value
                allowed = False
                if isinstance(file_kw, ast.Attribute):
                    allowed = (
                        isinstance(file_kw.value, ast.Name)
                        and file_kw.value.id == "sys"
                        and file_kw.attr == "stderr"
                    )
                if not allowed:
                    errors.append("plugin_host.py print() writes to stdout instead of stderr")

    # sys.stdout usage only inside _send_message
    for node, fn in _walk_with_function(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
            n, owner = _call_name(node)
            if owner == "sys" and n == "write":
                # sys.stdout.write is Attribute(value=Attribute(sys,stdout), attr=write)
                pass
        if isinstance(node, ast.Attribute) and node.attr == "stdout":
            if isinstance(node.value, ast.Name) and node.value.id == "sys":
                if fn != "_send_message":
                    errors.append(
                        f"plugin_host.py references sys.stdout outside _send_message (in {fn or '<module>'})"
                    )

    if not imports_grounded:
        errors.append("plugin_host.py does not import grounded_kernel")
    if not imports_plugins:
        errors.append("plugin_host.py does not import grounded_kernel.plugins registry")
    notes.append("plugin_host.py imports real grounded_kernel plugins package")
    return notes


def audit_no_copied_plugins(errors: List[str]) -> None:
    real_names = {p.name for p in PLUGINS_DIR.glob("*.py")}
    if not real_names:
        errors.append(f"no real plugin modules found under {PLUGINS_DIR}")
        return
    for path in sorted(BRIDGE_DIR.rglob("*.py")):
        if path.name in real_names:
            errors.append(f"copied plugin source under bridge dir: {path}")
    # Probe/eval helpers may exist; ensure non-test bridge modules do not
    # re-implement a plugin manifest/VERBS contract.
    for path in sorted(BRIDGE_DIR.glob("*.py")):
        if path.name == "plugin_host.py":
            continue
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"))
        except Exception:
            continue
        for node in tree.body:
            if isinstance(node, ast.Assign):
                for target in node.targets:
                    if isinstance(target, ast.Name) and target.id == "VERBS":
                        # Only disallow if the file also defines manifest(); probe
                        # scripts must not be plugin implementations.
                        if any(
                            isinstance(n, ast.FunctionDef) and n.name == "manifest"
                            for n in tree.body
                        ):
                            errors.append(
                                f"plugin implementation copy found under bridge dir: {path}"
                            )


def audit_module(path: Path, label: str, errors: List[str]) -> None:
    try:
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except Exception as exc:
        errors.append(f"cannot parse {label} ({path}): {exc}")
        return
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name.split(".")[0] in FORBIDDEN_IMPORTS:
                    errors.append(f"{label} imports forbidden module {alias.name!r}")
        elif isinstance(node, ast.ImportFrom):
            module = node.module or ""
            if module.split(".")[0] in FORBIDDEN_IMPORTS:
                errors.append(f"{label} imports from forbidden module {module!r}")
            if module == "os" and any(
                a.name in FORBIDDEN_OS_ATTRS for a in node.names
            ):
                errors.append(f"{label} imports forbidden os API")
        elif isinstance(node, ast.Attribute):
            if (
                isinstance(node.value, ast.Name)
                and node.value.id == "os"
                and node.attr in FORBIDDEN_OS_ATTRS
            ):
                errors.append(f"{label} references forbidden os.{node.attr}")
        elif isinstance(node, ast.Call):
            name, owner = _call_name(node)
            if owner == "os" and name in FORBIDDEN_OS_ATTRS:
                errors.append(f"{label} calls forbidden os.{name}()")
            if isinstance(node.func, ast.Name) and node.func.id in {
                "posix_spawn",
                "posix_spawnp",
            }:
                errors.append(f"{label} calls forbidden {node.func.id}()")


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Plugin-host boundary audit")
    parser.add_argument("--plugin-host", default=str(PLUGIN_HOST))
    ns = parser.parse_args(argv)
    plugin_host = Path(ns.plugin_host)
    if not plugin_host.is_file():
        print(f"AUDIT BOUNDARY ERROR: plugin_host not found: {plugin_host}", file=sys.stderr)
        return 2
    errors: List[str] = []
    notes = audit_plugin_host(plugin_host, errors)
    audit_no_copied_plugins(errors)
    for name in IN_SCOPE_PLUGINS:
        p = PLUGINS_DIR / f"{name}.py"
        if not p.is_file():
            errors.append(f"real plugin module missing: {p}")
            continue
        audit_module(p, f"plugins/{name}.py", errors)
        notes.append(f"in-scope real plugin AST clean: plugins/{name}.py")
    for note in notes:
        print(note)
    if errors:
        print(f"AUDIT BOUNDARY FAIL: {len(errors)} finding(s)")
        for err in errors:
            print(f"  - {err}")
        return 1
    print("AUDIT BOUNDARY PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
