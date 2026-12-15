"""Shared fixtures and helpers for the root ldlt-gkern test suite.

The suite is stdlib-only apart from pytest itself.  Every component test runs
the real repository commands (cargo, node, python scripts, shell CI gates) and
captures stdout/stderr so failures carry actionable diagnostics.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Iterable, Mapping, Sequence

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
CONFIG_PATH = REPO_ROOT / "config" / "default.json"


class CommandResult:
    """Result of a captured subprocess invocation."""

    def __init__(self, argv: Sequence[str], cwd: Path, proc: subprocess.CompletedProcess):
        self.argv = list(argv)
        self.cwd = Path(cwd)
        self.returncode = proc.returncode
        self.stdout = proc.stdout or ""
        self.stderr = proc.stderr or ""

    def __str__(self) -> str:
        return " ".join(self.argv)

    def tail(self, text: str, limit: int = 6000) -> str:
        if len(text) <= limit:
            return text
        return "...<truncated>...\n" + text[-limit:]

    def diagnostics(self) -> str:
        return (
            f"command: {self}\n"
            f"cwd: {self.cwd}\n"
            f"exit: {self.returncode}\n"
            f"--- stdout (tail) ---\n{self.tail(self.stdout)}\n"
            f"--- stderr (tail) ---\n{self.tail(self.stderr)}"
        )

    def assert_ok(self, label: str = "") -> "CommandResult":
        assert self.returncode == 0, (
            (f"[{label}] " if label else "") + f"command failed\n" + self.diagnostics()
        )
        return self


def run_command(
    argv: Sequence[str],
    *,
    cwd: Path | str = REPO_ROOT,
    env: Mapping[str, str] | None = None,
    timeout: float = 300.0,
    input_text: str | None = None,
) -> CommandResult:
    """Run a command with captured output and a hard timeout."""
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    try:
        proc = subprocess.run(
            list(argv),
            cwd=str(cwd),
            env=merged_env,
            input=input_text,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        stdout = exc.stdout if isinstance(exc.stdout, str) else (exc.stdout or b"").decode("utf-8", "replace")
        stderr = exc.stderr if isinstance(exc.stderr, str) else (exc.stderr or b"").decode("utf-8", "replace")
        raise AssertionError(
            f"command timed out after {timeout}s: {' '.join(argv)}\n"
            f"cwd: {cwd}\n--- stdout (tail) ---\n{stdout[-4000:]}\n"
            f"--- stderr (tail) ---\n{stderr[-4000:]}"
        ) from exc
    return CommandResult(argv, Path(cwd), proc)


def require_executable(name: str) -> str:
    """Return an executable path or skip with an explicit environment reason."""
    path = shutil.which(name)
    if not path:
        pytest.skip(f"required external toolchain missing from PATH: {name}")
    return path


def require_path(path: Path, reason: str) -> Path:
    if not path.exists():
        pytest.skip(f"required environment prerequisite missing: {reason} ({path})")
    return path


def load_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


@pytest.fixture(scope="session")
def repo_root() -> Path:
    return REPO_ROOT


@pytest.fixture(scope="session")
def default_config():
    """Load config/default.json when present; do not fail fixtures if absent.

    The repository-contract test asserts its presence explicitly so a missing
    config is reported as a contract failure rather than a collection error.
    """
    if not CONFIG_PATH.is_file():
        return None
    try:
        return load_json(CONFIG_PATH)
    except (OSError, json.JSONDecodeError):
        return None


@pytest.fixture
def run():
    return run_command


@pytest.fixture
def workspace_snapshot():
    """Snapshot files under given directories and restore them on teardown.

    Used around component CI scripts that legitimately refresh generated
    report artifacts under phase2/phase3 so the root test run does not leave
    tracked report churn behind.
    """
    import tempfile

    saved: list[tuple[Path, Path | None]] = []
    roots: list[Path] = []
    tmp = Path(tempfile.mkdtemp(prefix="gkh-snapshot-"))

    def snapshot(paths: Iterable[Path]):
        for idx, path in enumerate(paths):
            path = Path(path)
            roots.append(path)
            if not path.exists():
                saved.append((path, None))
                continue
            backup = tmp / f"root-{idx}"
            if path.is_dir():
                shutil.copytree(path, backup, symlinks=True)
            else:
                backup.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, backup)
            saved.append((path, backup))

    yield snapshot

    # Remove anything new, then restore originals.
    for path, backup in saved:
        if path.is_dir():
            shutil.rmtree(path, ignore_errors=True)
        elif path.exists() or path.is_symlink():
            path.unlink()
    for path, backup in saved:
        if backup is None:
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        if backup.is_dir():
            shutil.copytree(backup, path, symlinks=True)
        else:
            shutil.copy2(backup, path)
    shutil.rmtree(tmp, ignore_errors=True)
