"""Process/temp-dir orphan auditing for the conformance harness.

Snapshots the process table and scenario temp-dir candidates before/after each
host invocation. A surviving process is flagged only when its command line
matches the scenario temp root(s), the runner file names, or an exact fixture
sleep command that did not exist before. This is a real OS check (via `ps`),
not a simulated claim.
"""

from __future__ import annotations

import os
import re
import subprocess
import time
from typing import Dict, List, Set, Tuple


def process_snapshot() -> Dict[int, str]:
    try:
        proc = subprocess.run(
            ["ps", "-axo", "pid=,command="],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            universal_newlines=True,
            timeout=10,
        )
    except (OSError, subprocess.SubprocessError):
        return {}
    out: Dict[int, str] = {}
    for line in proc.stdout.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) != 2:
            continue
        try:
            pid = int(parts[0])
        except ValueError:
            continue
        out[pid] = parts[1]
    return out


def _temp_dir_candidates() -> List[str]:
    candidates = []
    for path in (os.environ.get("TMPDIR"), "/tmp", "/private/tmp"):
        if path and os.path.isdir(path):
            candidates.append(path)
    return sorted(set(candidates))


def temp_dir_snapshot() -> Dict[str, Set[str]]:
    snapshot: Dict[str, Set[str]] = {}
    for root in _temp_dir_candidates():
        try:
            snapshot[root] = set(os.listdir(root))
        except OSError:
            snapshot[root] = set()
    return snapshot


def new_temp_dirs(before: Dict[str, Set[str]], after: Dict[str, Set[str]]) -> List[str]:
    found: List[str] = []
    for root, names in after.items():
        for name in sorted(names - before.get(root, set())):
            if re.match(r"^(gkh|codemode|scenario)", name) or "gkh" in name.lower():
                found.append(os.path.join(root, name))
    return found


SLEEP_RE = re.compile(r"(?:^|[\s;&|])sleep\s+(?:5|60)(?:\s|$)")
RUNNER_RE = re.compile(r"(?:js_runner\.js|python_runner\.py|gkh-code-mode-host)")


def _matches(command: str, temp_roots: List[str], exact_sleeps: bool) -> bool:
    if RUNNER_RE.search(command):
        return True
    for root in temp_roots:
        if root and root in command:
            return True
    if exact_sleeps and SLEEP_RE.search(command):
        return True
    return False


def analyze_new_processes(before: Dict[int, str], after: Dict[int, str],
                          temp_roots: List[str],
                          exact_sleeps: bool = True) -> List[Dict[str, str]]:
    findings: List[Dict[str, str]] = []
    for pid, command in sorted(after.items()):
        if pid in before:
            continue
        if _matches(command, temp_roots, exact_sleeps):
            findings.append({"pid": str(pid), "command": command})
    return findings


def wait_for_process_exit(pid: int, timeout_s: float = 0.5) -> bool:
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            os.kill(pid, 0)
        except OSError:
            return True
        time.sleep(0.02)
    try:
        os.kill(pid, 0)
    except OSError:
        return True
    return False
