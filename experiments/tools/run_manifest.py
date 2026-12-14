#!/usr/bin/env python3
"""Dependency-free MLOps run manifest / results ledger tooling for GKH experiments.

Works with Python 3.9+ stdlib only. All hashes are SHA-256 (lowercase hex).
Manifests and ledger rows are treated as immutable once written.
"""

from __future__ import annotations

import argparse
import contextlib
import datetime
import errno
import hashlib
import json
import os
import platform
import posixpath
import re
import subprocess
import sys
import urllib.parse
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

try:  # POSIX advisory locking; optional on non-POSIX platforms
    import fcntl  # type: ignore
except ImportError:  # pragma: no cover
    fcntl = None  # type: ignore

SCHEMA_VERSION = "1.0.0"
HARNESS_VERSION = "gkh-experiments/0.1.0"
STATUSES = ("success", "failure", "error", "timeout", "cancelled", "skipped")
IDENT_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
TS_RE = re.compile(
    r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,6}))?Z$"
)

LEDGER_COLUMNS = (
    "run_id",
    "timestamp_utc",
    "phase",
    "experiment_id",
    "commit",
    "submodule_commit",
    "config_hash",
    "eval_set_sha256",
    "model_id",
    "status",
    "task_success_rate",
    "wrong_claim_rate",
    "abstention_correctness",
    "tokens_total",
    "wall_time_s",
    "cost_usd",
    "verdict",
    "manifest_path",
    "manifest_sha256",
    "notes",
)
LEDGER_HEADER = "\t".join(LEDGER_COLUMNS)


class ManifestError(Exception):
    """Validation / immutability / ledger error with secret-safe messages."""


# ---------------------------------------------------------------------------
# Hashing and canonical JSON
# ---------------------------------------------------------------------------


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _reject_constant(token: str) -> None:
    raise ManifestError("non-finite JSON number is not allowed: %s" % token)


def _no_duplicate_keys(pairs: List[Tuple[str, Any]]) -> Dict[str, Any]:
    out: Dict[str, Any] = {}
    for key, value in pairs:
        if key in out:
            raise ManifestError("duplicate JSON object key: %r" % key)
        out[key] = value
    return out


def json_loads_strict(text: str, label: str = "JSON") -> Any:
    try:
        return json.loads(
            text,
            object_pairs_hook=_no_duplicate_keys,
            parse_constant=_reject_constant,
        )
    except ManifestError:
        raise
    except json.JSONDecodeError as exc:
        # JSONDecodeError messages contain positions only, never document content.
        raise ManifestError(
            "invalid %s: %s at line %d column %d"
            % (label, exc.msg, exc.lineno, exc.colno)
        ) from None


def load_json_file(path: str, label: Optional[str] = None) -> Any:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            text = fh.read()
    except OSError as exc:
        raise ManifestError("cannot read %s %r: %s" % (label or "file", path, exc.strerror)) from None
    return json_loads_strict(text, label or "JSON file")


def canonical_json_bytes(value: Any) -> bytes:
    """Deterministic compact JSON: sorted keys, UTF-8, no NaN/Infinity."""
    try:
        text = json.dumps(
            value,
            sort_keys=True,
            separators=(",", ":"),
            ensure_ascii=False,
            allow_nan=False,
        )
    except (TypeError, ValueError) as exc:
        raise ManifestError("value is not canonical JSON: %s" % exc) from None
    return text.encode("utf-8")


def canonical_json_sha256(value: Any) -> str:
    return sha256_bytes(canonical_json_bytes(value))


def hash_config_file(path: str) -> Dict[str, str]:
    """Return raw file hash and canonical JSON hash for a JSON config file."""
    with open(path, "rb") as fh:
        raw = fh.read()
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise ManifestError("config file %r is not valid UTF-8" % path) from None
    value = json_loads_strict(text, "config JSON")
    return {
        "path": path,
        "raw_sha256": sha256_bytes(raw),
        "canonical_sha256": canonical_json_sha256(value),
    }


def hash_file_entry(path: str) -> Dict[str, Any]:
    st = os.stat(path)
    if not os.path.isfile(path):
        raise ManifestError("not a regular file: %r" % path)
    return {"path": path, "type": "file", "size": st.st_size, "sha256": sha256_file(path)}


# ---------------------------------------------------------------------------
# Artifact capture / tree hashing
# ---------------------------------------------------------------------------


def _symlink_entry(root: str, abspath: str, relpath: str) -> Dict[str, Any]:
    target = os.readlink(abspath)
    data = target.encode("utf-8", errors="surrogateescape")
    return {
        "path": relpath,
        "type": "symlink",
        "size": len(data),
        "sha256": sha256_bytes(data),
        "target": target,
    }


def capture_artifacts(root: str) -> List[Dict[str, Any]]:
    """Capture regular files and symlinks under root in deterministic order.

    Paths are relative to root with POSIX separators. Directories themselves are
    not represented (an empty directory captures as an empty list).
    """
    root = os.path.abspath(os.fspath(root))
    if not os.path.isdir(root):
        raise ManifestError("artifact root is not a directory: %r" % root)
    entries: List[Dict[str, Any]] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        # Symlinked directories are reported as symlinks, never traversed.
        kept_dirs = []
        for d in dirnames:
            full = os.path.join(dirpath, d)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            if os.path.islink(full):
                entries.append(_symlink_entry(root, full, rel))
            else:
                kept_dirs.append(d)
        dirnames[:] = kept_dirs
        for name in filenames:
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            if os.path.islink(full):
                entries.append(_symlink_entry(root, full, rel))
            elif os.path.isfile(full):
                entries.append(
                    {
                        "path": rel,
                        "type": "file",
                        "size": os.path.getsize(full),
                        "sha256": sha256_file(full),
                    }
                )
            else:
                raise ManifestError("unsupported special file in artifacts: %r" % rel)
    entries.sort(key=lambda e: e["path"])
    return entries


def _normalize_artifact_prefix(prefix: Optional[str]) -> str:
    if prefix is None or prefix in ("", "."):
        return ""
    if not isinstance(prefix, str):
        raise ManifestError("artifact prefix must be a string")
    p = prefix.replace(os.sep, "/")
    if p.startswith("/") or "\\" in p or "\x00" in p:
        raise ManifestError("artifact prefix must be a relative POSIX path")
    p = p.rstrip("/")
    if not p or p == ".":
        return ""
    norm = posixpath.normpath(p)
    if norm != p or norm == ".." or norm.startswith("../"):
        raise ManifestError("artifact prefix must not contain traversal or redundant segments")
    return norm


def _join_artifact_path(prefix: str, rel: str) -> str:
    return rel if not prefix else prefix + "/" + rel


def _capture_artifact_source(source: str, prefix: Optional[str]) -> List[Dict[str, Any]]:
    src = os.fspath(source)
    pfx = _normalize_artifact_prefix(prefix)
    if os.path.islink(src):
        rel = os.path.basename(os.path.normpath(src))
        entry = _symlink_entry(os.path.dirname(os.path.abspath(src)), src, rel)
        entry["path"] = _join_artifact_path(pfx, rel)
        return [entry]
    if os.path.isfile(src):
        rel = os.path.basename(os.path.normpath(src))
        return [
            {
                "path": _join_artifact_path(pfx, rel),
                "type": "file",
                "size": os.path.getsize(src),
                "sha256": sha256_file(src),
            }
        ]
    if os.path.isdir(src):
        out = []
        for entry in capture_artifacts(src):
            prefixed = dict(entry)
            prefixed["path"] = _join_artifact_path(pfx, entry["path"])
            out.append(prefixed)
        return out
    raise ManifestError("artifact source does not exist: %r" % src)


def capture_artifact_sources(
    sources: Sequence[Tuple[str, Optional[str]]]
) -> List[Dict[str, Any]]:
    """Capture multiple file/directory sources under optional destination prefixes.

    Each source is ``(source_path, prefix)``. Files are recorded as
    ``<prefix>/<basename>``; directories keep relative paths beneath the prefix.
    Resulting artifact paths are unique and sorted deterministically.
    """
    entries: List[Dict[str, Any]] = []
    seen = set()
    for spec in sources:
        if not isinstance(spec, (tuple, list)) or len(spec) != 2:
            raise ManifestError("artifact source spec must be (source_path, prefix)")
        source, prefix = spec
        for entry in _capture_artifact_source(source, prefix):
            if entry["path"] in seen:
                raise ManifestError("duplicate artifact path: %r" % entry["path"])
            seen.add(entry["path"])
            entries.append(entry)
    entries.sort(key=lambda e: e["path"])
    return entries


def hash_tree(root: str) -> Dict[str, Any]:
    """Deterministic aggregate hash of an artifacts directory."""
    entries = capture_artifacts(root)
    h = hashlib.sha256()
    total_size = 0
    for entry in entries:
        line = "%s\0%s\0%d\0%s\n" % (
            entry["type"],
            entry["path"],
            entry["size"],
            entry["sha256"],
        )
        h.update(line.encode("utf-8"))
        total_size += entry["size"]
    return {
        "root": os.fspath(root),
        "sha256": h.hexdigest(),
        "file_count": len(entries),
        "total_size": total_size,
    }


# ---------------------------------------------------------------------------
# Git state capture (honest about missing / dirty state)
# ---------------------------------------------------------------------------


def _run_git(repo: str, args: Sequence[str]) -> Tuple[int, str, str]:
    env = dict(os.environ)
    env["LC_ALL"] = "C"
    try:
        proc = subprocess.run(
            ["git", "-C", repo] + list(args),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            universal_newlines=True,
            env=env,
        )
    except OSError as exc:
        return 127, "", "git executable unavailable: %s" % exc.strerror
    return proc.returncode, proc.stdout, proc.stderr


def _unavailable_git(error: str) -> Dict[str, Any]:
    return {
        "available": False,
        "sha": None,
        "dirty": None,
        "status_count": None,
        "error": error,
    }


def git_info(repo: str) -> Dict[str, Any]:
    """Inspect a git repository root; never walks up to an enclosing repository."""
    repo_abs = os.path.abspath(os.fspath(repo))
    if not os.path.exists(repo_abs):
        return _unavailable_git("repository path does not exist")
    if not os.path.isdir(repo_abs):
        return _unavailable_git("repository path is not a directory")
    rc, out, err = _run_git(repo_abs, ["rev-parse", "--show-toplevel"])
    if rc != 0:
        msg = err.strip().splitlines()[-1] if err.strip() else "git rev-parse failed"
        return _unavailable_git("not a git repository: %s" % msg)
    toplevel = out.strip()
    if os.path.realpath(toplevel) != os.path.realpath(repo_abs):
        return _unavailable_git("path is not a git repository root (or submodule is uninitialized)")
    rc, out, err = _run_git(repo_abs, ["rev-parse", "--verify", "HEAD"])
    if rc != 0:
        msg = err.strip().splitlines()[-1] if err.strip() else "HEAD unavailable"
        return _unavailable_git("git HEAD unavailable: %s" % msg)
    sha = out.strip()
    if not COMMIT_RE.match(sha):
        return _unavailable_git("unexpected git HEAD format")
    rc, out, err = _run_git(repo_abs, ["status", "--porcelain", "--untracked-files=normal"])
    if rc != 0:
        msg = err.strip().splitlines()[-1] if err.strip() else "git status failed"
        return {
            "available": True,
            "sha": sha,
            "dirty": None,
            "status_count": None,
            "error": "cannot determine dirty state: %s" % msg,
        }
    lines = [line for line in out.splitlines() if line]
    return {
        "available": True,
        "sha": sha,
        "dirty": bool(lines),
        "status_count": len(lines),
        "error": None,
    }


def collect_git_info(
    parent_repo: str = ".", submodule_rel: str = "grounded-kernel"
) -> Dict[str, Any]:
    parent = git_info(parent_repo)
    sub_path = os.path.join(parent_repo, submodule_rel)
    submodule = git_info(sub_path)
    submodule["path"] = submodule_rel.replace(os.sep, "/")
    return {"parent": parent, "submodule": submodule}


# ---------------------------------------------------------------------------
# Secret detection (never echoes secret values)
# ---------------------------------------------------------------------------

_SECRET_KEY_SUBSTRINGS = (
    "password",
    "passwd",
    "passphrase",
    "secret",
    "credential",
    "authorization",
    "bearer",
    "cookie",
    "api_key",
    "apikey",
    "access_key",
    "private_key",
    "signing_key",
    "encryption_key",
    "auth_key",
    "client_key",
)

_SECRET_VALUE_PATTERNS = (
    ("openai-like-key", re.compile(r"\bsk-(?:proj-)?[A-Za-z0-9_-]{16,}")),
    ("github-token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}")),
    ("github-pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}")),
    ("slack-token", re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}")),
    ("aws-access-key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("google-api-key", re.compile(r"\bAIza[0-9A-Za-z_-]{30,}")),
    ("private-key-block", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("bearer-header", re.compile(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{10,}")),
    ("jwt", re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}")),
    (
        "credential-assignment",
        re.compile(
            r"(?i)\b(?:api[_-]?key|secret|password|passwd|access[_-]?token|auth[_-]?token)"
            r"\s*[:=]\s*['\"]?[A-Za-z0-9_\-./+=]{6,}"
        ),
    ),
    ("url-userinfo", re.compile(r"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^/\s:@]+:[^/\s@]+@")),
)


def _normalize_key(key: str) -> str:
    norm = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", key)
    norm = re.sub(r"[^A-Za-z0-9]+", "_", norm).strip("_").lower()
    return norm


def is_secret_like_key(key: str) -> bool:
    norm = _normalize_key(key)
    if not norm:
        return False
    if norm == "token" or norm.endswith("_token"):
        return True
    return any(sub in norm for sub in _SECRET_KEY_SUBSTRINGS)


def _secret_value_pattern(value: str) -> Optional[str]:
    for name, pattern in _SECRET_VALUE_PATTERNS:
        if pattern.search(value):
            return name
    return None


def secret_scan(value: Any, path: str = "$") -> List[Dict[str, str]]:
    """Return redacted violations for secret-like keys or values."""
    violations: List[Dict[str, str]] = []
    if isinstance(value, dict):
        for raw_key, child in value.items():
            key = str(raw_key)
            if _secret_value_pattern(key):
                child_path = "%s.<redacted-key>" % path
            else:
                child_path = "%s.%s" % (path, key)
            if is_secret_like_key(key):
                violations.append({"path": child_path, "reason": "secret-like key"})
                continue
            violations.extend(secret_scan(child, child_path))
    elif isinstance(value, (list, tuple)):
        for idx, child in enumerate(value):
            violations.extend(secret_scan(child, "%s[%d]" % (path, idx)))
    elif isinstance(value, str):
        pattern_name = _secret_value_pattern(value)
        if pattern_name:
            violations.append(
                {
                    "path": path,
                    "reason": "secret-like value (pattern %s, redacted)" % pattern_name,
                }
            )
    return violations


def _format_violations(violations: Sequence[Dict[str, str]], limit: int = 20) -> str:
    shown = [
        "%s: %s" % (v["path"], v["reason"]) for v in violations[:limit]
    ]
    if len(violations) > limit:
        shown.append("... and %d more" % (len(violations) - limit))
    return "; ".join(shown)


# ---------------------------------------------------------------------------
# Timestamp helpers
# ---------------------------------------------------------------------------


def utc_now_iso() -> str:
    return (
        datetime.datetime.now(datetime.timezone.utc)
        .isoformat(timespec="microseconds")
        .replace("+00:00", "Z")
    )


def parse_utc_timestamp(value: Any) -> datetime.datetime:
    if not isinstance(value, str):
        raise ValueError("timestamp must be a string")
    match = TS_RE.match(value)
    if not match:
        raise ValueError("timestamp must be UTC ISO-8601 ending in Z")
    year, month, day, hour, minute, second, frac = match.groups()
    micro = int((frac or "").ljust(6, "0"))
    try:
        return datetime.datetime(
            int(year), int(month), int(day), int(hour), int(minute), int(second),
            micro, tzinfo=datetime.timezone.utc,
        )
    except ValueError:
        raise ValueError("invalid calendar timestamp") from None


# ---------------------------------------------------------------------------
# Manifest construction, validation, writing
# ---------------------------------------------------------------------------


def _is_hash(value: Any) -> bool:
    return isinstance(value, str) and bool(SHA256_RE.match(value))


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _require_str(errors: List[str], obj: Dict[str, Any], key: str, path: str) -> None:
    value = obj.get(key)
    if not isinstance(value, str):
        errors.append("%s.%s must be a string" % (path, key))


def _validate_git_state(errors: List[str], state: Any, path: str) -> None:
    if not isinstance(state, dict):
        errors.append("%s must be an object" % path)
        return
    allowed = {"available", "sha", "dirty", "status_count", "error"}
    if path.endswith(".submodule"):
        allowed.add("path")
    extra = sorted(set(state) - allowed)
    if extra:
        errors.append("%s has unexpected keys: %s" % (path, ", ".join(extra)))
    for key in ("available", "sha", "dirty", "status_count", "error"):
        if key not in state:
            errors.append("%s.%s is required" % (path, key))
    available = state.get("available")
    if not isinstance(available, bool):
        errors.append("%s.available must be a boolean" % path)
        return
    sha = state.get("sha")
    dirty = state.get("dirty")
    status_count = state.get("status_count")
    error = state.get("error")
    if path.endswith(".submodule"):
        spath = state.get("path")
        if not isinstance(spath, str) or not spath:
            errors.append("%s.path must be a non-empty string" % path)
    if available:
        if not isinstance(sha, str) or not COMMIT_RE.match(sha):
            errors.append("%s.sha must be a 40-char lowercase hex commit when available" % path)
        if not isinstance(dirty, bool):
            errors.append("%s.dirty must be a boolean when available" % path)
        if not _is_int(status_count) or status_count < 0:
            errors.append("%s.status_count must be a non-negative integer when available" % path)
        if error is not None:
            errors.append("%s.error must be null when available" % path)
        if isinstance(dirty, bool) and _is_int(status_count):
            if dirty and status_count == 0:
                errors.append("%s dirty=true requires status_count >= 1" % path)
            if not dirty and status_count != 0:
                errors.append("%s dirty=false requires status_count == 0" % path)
    else:
        if sha is not None:
            errors.append("%s.sha must be null when unavailable" % path)
        if dirty is not None:
            errors.append("%s.dirty must be null when unavailable (do not guess)" % path)
        if status_count is not None:
            errors.append("%s.status_count must be null when unavailable" % path)
        if not isinstance(error, str) or not error:
            errors.append("%s.error must explain why git state is unavailable" % path)


def _validate_endpoint(url: Any, errors: List[str], path: str) -> None:
    if not isinstance(url, str):
        errors.append("%s must be a string" % path)
        return
    if url == "":
        return
    if any(ch.isspace() for ch in url):
        errors.append("%s must not contain whitespace" % path)
        return
    try:
        parts = urllib.parse.urlsplit(url)
    except ValueError:
        errors.append("%s is not a valid URL" % path)
        return
    if parts.scheme not in ("http", "https") or not parts.netloc:
        errors.append("%s must be an http(s) URL with a host" % path)
        return
    if parts.username is not None or parts.password is not None:
        errors.append("%s must not contain URL userinfo/credentials" % path)
    if parts.query or parts.fragment:
        errors.append("%s must be a base URL without query or fragment" % path)


def validate_manifest(manifest: Any) -> List[str]:
    """Validate a manifest against required fields and schema constraints.

    Returns a list of secret-safe error strings; empty list means valid.
    """
    errors: List[str] = []
    if not isinstance(manifest, dict):
        return ["manifest root must be a JSON object"]

    required_top = (
        "schema_version", "run_id", "experiment_id", "phase", "status",
        "timestamps", "git", "provenance", "config", "eval", "model",
        "prompt_config", "outcome", "metrics", "artifacts",
    )
    allowed_top = set(required_top) | {"track", "notes"}
    for key in required_top:
        if key not in manifest:
            errors.append("$.%s is required" % key)
    extra_top = sorted(set(manifest) - allowed_top)
    if extra_top:
        errors.append("unexpected top-level keys: %s" % ", ".join(extra_top))

    if manifest.get("schema_version") != SCHEMA_VERSION:
        errors.append("$.schema_version must equal %r" % SCHEMA_VERSION)

    for key in ("run_id", "experiment_id", "phase"):
        value = manifest.get(key)
        if not isinstance(value, str) or not IDENT_RE.match(value):
            errors.append("$.%s must match [A-Za-z0-9][A-Za-z0-9._-]*" % key)

    if manifest.get("status") not in STATUSES:
        errors.append("$.status must be one of: %s" % ", ".join(STATUSES))

    for key in ("track", "notes"):
        if key in manifest and not isinstance(manifest[key], str):
            errors.append("$.%s must be a string" % key)

    # Timestamps
    timestamps = manifest.get("timestamps")
    if not isinstance(timestamps, dict):
        errors.append("$.timestamps must be an object")
    else:
        expected = {"start_utc", "end_utc", "created_utc"}
        if set(timestamps) != expected:
            errors.append("$.timestamps must have exactly keys start_utc, end_utc, created_utc")
        parsed: Dict[str, datetime.datetime] = {}
        for key in expected:
            try:
                parsed[key] = parse_utc_timestamp(timestamps.get(key))
            except ValueError as exc:
                errors.append("$.timestamps.%s: %s" % (key, exc))
        if "start_utc" in parsed and "end_utc" in parsed:
            if parsed["end_utc"] < parsed["start_utc"]:
                errors.append("$.timestamps.end_utc must not precede start_utc")

    # Git
    git = manifest.get("git")
    if not isinstance(git, dict):
        errors.append("$.git must be an object")
    else:
        if set(git) != {"parent", "submodule"}:
            errors.append("$.git must have exactly keys parent and submodule")
        _validate_git_state(errors, git.get("parent"), "$.git.parent")
        _validate_git_state(errors, git.get("submodule"), "$.git.submodule")

    # Provenance
    provenance = manifest.get("provenance")
    if not isinstance(provenance, dict):
        errors.append("$.provenance must be an object")
    else:
        required_prov = {
            "harness_version", "adapter", "runtime", "permission_policy", "sandbox"
        }
        for key in required_prov:
            if key not in provenance:
                errors.append("$.provenance.%s is required" % key)
        extra_prov = sorted(set(provenance) - required_prov)
        if extra_prov:
            errors.append("$.provenance has unexpected keys: %s" % ", ".join(extra_prov))
        hv = provenance.get("harness_version")
        if not isinstance(hv, str) or not hv:
            errors.append("$.provenance.harness_version must be a non-empty string")
        for name in ("adapter", "runtime"):
            obj = provenance.get(name)
            p = "$.provenance.%s" % name
            if not isinstance(obj, dict):
                errors.append("%s must be an object" % p)
                continue
            if set(obj) != {"name", "version", "sha256"}:
                errors.append("%s must have exactly keys name, version, sha256" % p)
            for field in ("name", "version"):
                if not isinstance(obj.get(field), str) or not obj.get(field):
                    errors.append("%s.%s must be a non-empty string" % (p, field))
            if obj.get("sha256") is not None and not _is_hash(obj.get("sha256")):
                errors.append("%s.sha256 must be null or a sha256 hex digest" % p)
        for name in ("permission_policy", "sandbox"):
            if not isinstance(provenance.get(name), dict):
                errors.append("$.provenance.%s must be an object" % name)

    # Config / prompt / eval
    config = manifest.get("config")
    if not isinstance(config, dict):
        errors.append("$.config must be an object")
    else:
        if set(config) != {"path", "sha256", "canonical_sha256"}:
            errors.append("$.config must have exactly keys path, sha256, canonical_sha256")
        _require_str(errors, config, "path", "$.config")
        if not _is_hash(config.get("sha256")):
            errors.append("$.config.sha256 must be a sha256 hex digest")
        if not _is_hash(config.get("canonical_sha256")):
            errors.append("$.config.canonical_sha256 must be a sha256 hex digest")

    prompt_config = manifest.get("prompt_config")
    if not isinstance(prompt_config, dict):
        errors.append("$.prompt_config must be an object")
    else:
        if not set(prompt_config).issubset({"sha256", "source", "path"}) or "sha256" not in prompt_config or "source" not in prompt_config:
            errors.append("$.prompt_config requires sha256, source and only optional path")
        if not _is_hash(prompt_config.get("sha256")):
            errors.append("$.prompt_config.sha256 must be a sha256 hex digest")
        if not isinstance(prompt_config.get("source"), str) or not prompt_config.get("source"):
            errors.append("$.prompt_config.source must be a non-empty string")
        if "path" in prompt_config and not isinstance(prompt_config["path"], str):
            errors.append("$.prompt_config.path must be a string")

    ev = manifest.get("eval")
    if not isinstance(ev, dict):
        errors.append("$.eval must be an object")
    else:
        if not set(ev).issubset({"task_set_id", "sha256", "path"}):
            errors.append("$.eval has unexpected keys")
        if not isinstance(ev.get("task_set_id"), str) or not IDENT_RE.match(ev.get("task_set_id") or ""):
            errors.append("$.eval.task_set_id must be a non-empty identifier")
        if not _is_hash(ev.get("sha256")):
            errors.append("$.eval.sha256 must be a sha256 hex digest")
        if "path" in ev and ev["path"] is not None and not isinstance(ev["path"], str):
            errors.append("$.eval.path must be a string or null")

    # Model
    model = manifest.get("model")
    if not isinstance(model, dict):
        errors.append("$.model must be an object")
    else:
        if set(model) != {"model_id", "endpoint_base_url", "decoding_params"}:
            errors.append("$.model must have exactly keys model_id, endpoint_base_url, decoding_params")
        mid = model.get("model_id")
        if not isinstance(mid, str) or not mid:
            errors.append("$.model.model_id must be a non-empty string")
        _validate_endpoint(model.get("endpoint_base_url"), errors, "$.model.endpoint_base_url")
        if not isinstance(model.get("decoding_params"), dict):
            errors.append("$.model.decoding_params must be an object")

    # Outcome
    outcome = manifest.get("outcome")
    if not isinstance(outcome, dict):
        errors.append("$.outcome must be an object")
    else:
        if not set(outcome).issubset({"verdict", "failure_classification", "terminal_diagnostics"}):
            errors.append("$.outcome has unexpected keys")
        for key in ("verdict", "failure_classification"):
            if key in outcome and outcome[key] is not None and not isinstance(outcome[key], str):
                errors.append("$.outcome.%s must be a string or null" % key)
        if not isinstance(outcome.get("terminal_diagnostics"), dict):
            errors.append("$.outcome.terminal_diagnostics must be an object")

    # Metrics
    if not isinstance(manifest.get("metrics"), dict):
        errors.append("$.metrics must be an object")

    # Artifacts
    artifacts = manifest.get("artifacts")
    if not isinstance(artifacts, list):
        errors.append("$.artifacts must be an array")
    else:
        seen_paths = set()
        for idx, entry in enumerate(artifacts):
            p = "$.artifacts[%d]" % idx
            if not isinstance(entry, dict):
                errors.append("%s must be an object" % p)
                continue
            etype = entry.get("type")
            expected_keys = {"path", "type", "size", "sha256"}
            if etype == "symlink":
                expected_keys.add("target")
            if set(entry) != expected_keys:
                errors.append("%s must have exactly keys %s" % (p, ", ".join(sorted(expected_keys))))
            rel = entry.get("path")
            if not isinstance(rel, str) or not rel:
                errors.append("%s.path must be a non-empty relative path" % p)
            else:
                if rel.startswith("/") or "\\" in rel or "\x00" in rel:
                    errors.append("%s.path must be a sanitized relative POSIX path" % p)
                elif posixpath.normpath(rel) != rel or rel == "." or rel.startswith("../") or rel == "..":
                    errors.append("%s.path must not contain traversal segments" % p)
                elif rel in seen_paths:
                    errors.append("%s.path duplicates an earlier artifact path" % p)
                else:
                    seen_paths.add(rel)
            if etype not in ("file", "symlink"):
                errors.append("%s.type must be 'file' or 'symlink'" % p)
            size = entry.get("size")
            if not _is_int(size) or size < 0:
                errors.append("%s.size must be a non-negative integer" % p)
            if not _is_hash(entry.get("sha256")):
                errors.append("%s.sha256 must be a sha256 hex digest" % p)
            if etype == "symlink":
                if not isinstance(entry.get("target"), str):
                    errors.append("%s.target must be a string for symlinks" % p)

    violations = secret_scan(manifest)
    if violations:
        errors.append("secret-like content rejected: %s" % _format_violations(violations))
    return errors


def _resolve_config(config_path: Optional[str], config: Any) -> Dict[str, Any]:
    if config_path is not None and config is not None:
        raise ManifestError("provide either config_path or config, not both")
    if config_path is not None:
        with open(config_path, "rb") as fh:
            raw = fh.read()
        try:
            value = json_loads_strict(raw.decode("utf-8"), "config JSON")
        except UnicodeDecodeError:
            raise ManifestError("config file is not valid UTF-8") from None
        return {
            "path": os.fspath(config_path),
            "sha256": sha256_bytes(raw),
            "canonical_sha256": canonical_json_sha256(value),
        }
    if config is None:
        raise ManifestError("config file path or config object is required")
    canon = canonical_json_bytes(config)
    digest = sha256_bytes(canon)
    return {"path": "", "sha256": digest, "canonical_sha256": digest}


def build_manifest(
    *,
    run_id: str,
    experiment_id: str,
    phase: str,
    status: str,
    config_path: Optional[str] = None,
    config: Any = None,
    eval_task_set_id: str,
    eval_task_set_sha256: str,
    eval_path: Optional[str] = None,
    model_id: str,
    endpoint_base_url: str = "",
    decoding_params: Optional[Dict[str, Any]] = None,
    prompt_config_path: Optional[str] = None,
    prompt_config: Any = None,
    prompt_config_source: Optional[str] = None,
    harness_version: str = HARNESS_VERSION,
    track: str = "",
    notes: str = "",
    start_utc: Optional[str] = None,
    end_utc: Optional[str] = None,
    created_utc: Optional[str] = None,
    parent_repo: str = ".",
    submodule_rel: str = "grounded-kernel",
    git_parent: Optional[Dict[str, Any]] = None,
    git_submodule: Optional[Dict[str, Any]] = None,
    adapter_name: str = "python-oracle",
    adapter_version: str = "",
    adapter_sha256: Optional[str] = None,
    runtime_name: str = "python",
    runtime_version: Optional[str] = None,
    runtime_sha256: Optional[str] = None,
    permission_policy: Optional[Dict[str, Any]] = None,
    sandbox: Optional[Dict[str, Any]] = None,
    verdict: str = "",
    failure_classification: str = "",
    terminal_diagnostics: Optional[Dict[str, Any]] = None,
    metrics: Optional[Dict[str, Any]] = None,
    artifacts_root: Optional[str] = None,
    artifact_sources: Optional[Sequence[Tuple[str, Optional[str]]]] = None,
    artifacts: Optional[List[Dict[str, Any]]] = None,
) -> Dict[str, Any]:
    """Build a manifest dict from run inputs; timestamps/git/hashes auto-filled."""
    start = start_utc or utc_now_iso()
    end = end_utc or utc_now_iso()
    created = created_utc or utc_now_iso()

    config_block = _resolve_config(config_path, config)

    if prompt_config_path is not None and prompt_config is not None:
        raise ManifestError("provide either prompt_config_path or prompt_config, not both")
    if prompt_config_path is not None:
        prompt_hash = hash_config_file(prompt_config_path)["canonical_sha256"]
        prompt_block: Dict[str, Any] = {
            "sha256": prompt_hash,
            "source": prompt_config_source or "file",
            "path": os.fspath(prompt_config_path),
        }
    elif prompt_config is not None:
        prompt_block = {
            "sha256": canonical_json_sha256(prompt_config),
            "source": prompt_config_source or "inline",
        }
    else:
        prompt_block = {
            "sha256": config_block["canonical_sha256"],
            "source": prompt_config_source or "config",
        }

    if artifacts is not None and (artifacts_root is not None or artifact_sources is not None):
        raise ManifestError("provide explicit artifacts or capture sources, not both")
    artifact_list: List[Dict[str, Any]] = []
    if artifacts_root is not None:
        artifact_list.extend(capture_artifacts(artifacts_root))
    if artifact_sources is not None:
        artifact_list.extend(capture_artifact_sources(artifact_sources))
    if artifacts is not None:
        artifact_list = list(artifacts)
    artifact_list.sort(
        key=lambda e: e.get("path", "") if isinstance(e, dict) and isinstance(e.get("path"), str) else ""
    )

    if git_parent is None or git_submodule is None:
        collected = collect_git_info(parent_repo, submodule_rel)
        if git_parent is None:
            git_parent = collected["parent"]
        if git_submodule is None:
            git_submodule = collected["submodule"]
    else:
        git_submodule = dict(git_submodule)
        git_submodule.setdefault("path", submodule_rel.replace(os.sep, "/"))

    if not adapter_version:
        sub_sha = git_submodule.get("sha") if isinstance(git_submodule, dict) else None
        adapter_version = sub_sha or "unversioned"
    if runtime_version is None:
        runtime_version = platform.python_version()

    manifest: Dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "run_id": run_id,
        "experiment_id": experiment_id,
        "phase": phase,
        "track": track,
        "status": status,
        "timestamps": {
            "start_utc": start,
            "end_utc": end,
            "created_utc": created,
        },
        "git": {"parent": git_parent, "submodule": git_submodule},
        "provenance": {
            "harness_version": harness_version,
            "adapter": {
                "name": adapter_name,
                "version": adapter_version,
                "sha256": adapter_sha256,
            },
            "runtime": {
                "name": runtime_name,
                "version": runtime_version,
                "sha256": runtime_sha256,
            },
            "permission_policy": dict(permission_policy or {"profile": "unspecified"}),
            "sandbox": dict(sandbox or {"profile": "unspecified"}),
        },
        "config": config_block,
        "eval": {
            "task_set_id": eval_task_set_id,
            "sha256": eval_task_set_sha256,
            "path": eval_path,
        },
        "model": {
            "model_id": model_id,
            "endpoint_base_url": endpoint_base_url,
            "decoding_params": dict(decoding_params or {}),
        },
        "prompt_config": prompt_block,
        "outcome": {
            "verdict": verdict,
            "failure_classification": failure_classification,
            "terminal_diagnostics": dict(terminal_diagnostics or {}),
        },
        "metrics": dict(metrics or {}),
        "artifacts": artifact_list,
        "notes": notes,
    }
    errors = validate_manifest(manifest)
    if errors:
        raise ManifestError("manifest validation failed: " + "; ".join(errors))
    return manifest


def serialize_manifest(manifest: Dict[str, Any]) -> bytes:
    try:
        text = json.dumps(manifest, indent=2, sort_keys=True, ensure_ascii=False, allow_nan=False)
    except (TypeError, ValueError) as exc:
        raise ManifestError("manifest is not serializable: %s" % exc) from None
    return (text + "\n").encode("utf-8")


def write_manifest_bytes(path: str, data: bytes) -> str:
    """Write manifest bytes immutably (exclusive create); returns sha256."""
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    except OSError as exc:
        if exc.errno == errno.EEXIST:
            raise ManifestError("refusing to overwrite existing manifest: %r" % path) from None
        raise
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
    except BaseException:
        try:
            os.unlink(path)
        except OSError:
            pass
        raise
    return sha256_bytes(data)


def write_manifest(manifest: Dict[str, Any], path: str) -> str:
    errors = validate_manifest(manifest)
    if errors:
        raise ManifestError("manifest validation failed: " + "; ".join(errors))
    return write_manifest_bytes(path, serialize_manifest(manifest))


def load_manifest(path: str) -> Dict[str, Any]:
    value = load_json_file(path, "manifest")
    if not isinstance(value, dict):
        raise ManifestError("manifest root must be a JSON object")
    return value


def validate_manifest_file(path: str) -> List[str]:
    try:
        manifest = load_manifest(path)
    except ManifestError as exc:
        return [str(exc)]
    return validate_manifest(manifest)


# ---------------------------------------------------------------------------
# Results TSV ledger
# ---------------------------------------------------------------------------


def _scalar_cell(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return json.dumps(value, allow_nan=False)
    if isinstance(value, str):
        return value
    return canonical_json_bytes(value).decode("utf-8")


def _sanitize_notes(value: Any) -> str:
    if value is None:
        return ""
    text = value if isinstance(value, str) else _scalar_cell(value)
    return re.sub(r"[\t\r\n]+", " ", text).strip()


def _metric_value(metrics: Dict[str, Any], key: str) -> Any:
    if key in metrics:
        return metrics[key]
    if key == "tokens_total":
        tokens = metrics.get("tokens")
        if isinstance(tokens, dict):
            if "total" in tokens:
                return tokens["total"]
            inp, out = tokens.get("input"), tokens.get("output")
            if isinstance(inp, (int, float)) and not isinstance(inp, bool) and \
               isinstance(out, (int, float)) and not isinstance(out, bool):
                return inp + out
        for alt in ("total_tokens", "tokens"):
            if alt in metrics and isinstance(metrics[alt], (int, float)) and not isinstance(metrics[alt], bool):
                return metrics[alt]
        return None
    if key == "wall_time_s" and "wall_time_ms" in metrics:
        val = metrics["wall_time_ms"]
        if isinstance(val, (int, float)) and not isinstance(val, bool):
            return val / 1000.0
    return None


def row_from_manifest(
    manifest: Dict[str, Any],
    manifest_path: str,
    manifest_sha256: str,
    notes: str = "",
    verdict: Optional[str] = None,
) -> Dict[str, str]:
    errors = validate_manifest(manifest)
    if errors:
        raise ManifestError("manifest validation failed: " + "; ".join(errors))
    parent = manifest["git"]["parent"]
    sub = manifest["git"]["submodule"]
    metrics = manifest["metrics"]
    outcome = manifest["outcome"]
    row: Dict[str, str] = {
        "run_id": manifest["run_id"],
        "timestamp_utc": manifest["timestamps"]["end_utc"],
        "phase": manifest["phase"],
        "experiment_id": manifest["experiment_id"],
        "commit": parent["sha"] if parent.get("sha") else "unavailable",
        "submodule_commit": sub["sha"] if sub.get("sha") else "unavailable",
        "config_hash": manifest["config"]["canonical_sha256"],
        "eval_set_sha256": manifest["eval"]["sha256"],
        "model_id": manifest["model"]["model_id"],
        "status": manifest["status"],
        "task_success_rate": _scalar_cell(_metric_value(metrics, "task_success_rate")),
        "wrong_claim_rate": _scalar_cell(_metric_value(metrics, "wrong_claim_rate")),
        "abstention_correctness": _scalar_cell(_metric_value(metrics, "abstention_correctness")),
        "tokens_total": _scalar_cell(_metric_value(metrics, "tokens_total")),
        "wall_time_s": _scalar_cell(_metric_value(metrics, "wall_time_s")),
        "cost_usd": _scalar_cell(_metric_value(metrics, "cost_usd")),
        "verdict": (verdict if verdict is not None else outcome.get("verdict") or ""),
        "manifest_path": manifest_path,
        "manifest_sha256": manifest_sha256,
        "notes": notes,
    }
    return _normalize_ledger_row(row)


def _normalize_ledger_row(row: Dict[str, Any]) -> Dict[str, str]:
    columns = set(LEDGER_COLUMNS)
    missing = [c for c in LEDGER_COLUMNS if c not in row]
    if missing:
        raise ManifestError("ledger row missing required columns: %s" % ", ".join(missing))
    extra = sorted(set(row) - columns)
    if extra:
        raise ManifestError("ledger row has unexpected columns: %s" % ", ".join(extra))
    normalized: Dict[str, str] = {}
    for col in LEDGER_COLUMNS:
        value = row[col]
        if col == "notes":
            cell = _sanitize_notes(value)
        else:
            cell = _scalar_cell(value)
            if any(ch in cell for ch in ("\t", "\r", "\n", "\x00")):
                raise ManifestError("ledger column %r must not contain tabs/newlines" % col)
        normalized[col] = cell
    if not normalized["run_id"]:
        raise ManifestError("ledger row run_id must be non-empty")
    if not IDENT_RE.match(normalized["run_id"]):
        raise ManifestError("ledger row run_id has invalid characters")
    violations = secret_scan(normalized)
    if violations:
        raise ManifestError(
            "secret-like content rejected in ledger row: %s" % _format_violations(violations)
        )
    return normalized


def _validate_ledger_text(text: str) -> List[str]:
    errors: List[str] = []
    if not text:
        return ["ledger is empty; expected header row"]
    if not text.endswith("\n"):
        errors.append("ledger must end with a newline")
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines = lines[:-1]
    if not lines:
        return ["ledger is empty; expected header row"]
    if lines[0] != LEDGER_HEADER:
        errors.append("ledger header does not match canonical required columns")
        return errors
    seen = set()
    for lineno, line in enumerate(lines[1:], start=2):
        if line == "":
            errors.append("line %d: blank row not allowed" % lineno)
            continue
        cells = line.split("\t")
        if len(cells) != len(LEDGER_COLUMNS):
            errors.append(
                "line %d: expected %d columns, found %d"
                % (lineno, len(LEDGER_COLUMNS), len(cells))
            )
            continue
        row = dict(zip(LEDGER_COLUMNS, cells))
        rid = row["run_id"]
        if not rid:
            errors.append("line %d: run_id is empty" % lineno)
        elif rid in seen:
            errors.append("line %d: duplicate run_id %r" % (lineno, rid))
        else:
            seen.add(rid)
        violations = secret_scan(row)
        if violations:
            errors.append("line %d: secret-like content: %s" % (lineno, _format_violations(violations)))
        for col, val in row.items():
            if "\r" in val or "\x00" in val:
                errors.append("line %d column %s: control character not allowed" % (lineno, col))
    return errors


def validate_ledger(path: str) -> List[str]:
    try:
        with open(path, "rb") as fh:
            raw = fh.read()
    except OSError as exc:
        return ["cannot read ledger: %s" % exc.strerror]
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        return ["ledger is not valid UTF-8"]
    return _validate_ledger_text(text)


def _flock(fd: int, exclusive: bool) -> None:
    if fcntl is None:
        return
    try:
        fcntl.flock(fd, fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH)
    except OSError:  # pragma: no cover
        pass


def _funlock(fd: int) -> None:
    if fcntl is None:
        return
    try:
        fcntl.flock(fd, fcntl.LOCK_UN)
    except OSError:  # pragma: no cover
        pass


def _read_all_fd(fd: int) -> bytes:
    os.lseek(fd, 0, os.SEEK_SET)
    chunks = []
    while True:
        chunk = os.read(fd, 1024 * 1024)
        if not chunk:
            break
        chunks.append(chunk)
    return b"".join(chunks)


def init_ledger(path: str) -> None:
    """Create a header-only ledger if absent; validate it if present (never rewrite)."""
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o644)
    try:
        _flock(fd, True)
        raw = _read_all_fd(fd)
        if not raw:
            os.write(fd, (LEDGER_HEADER + "\n").encode("utf-8"))
            os.fsync(fd)
            return
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            raise ManifestError("ledger is not valid UTF-8") from None
        errors = _validate_ledger_text(text)
        if errors:
            raise ManifestError("ledger validation failed: " + "; ".join(errors))
    finally:
        _funlock(fd)
        os.close(fd)


def _precheck_ledger_append(path: str, normalized_row: Dict[str, str]) -> None:
    """Non-mutating check that appending the row would succeed (used before manifest write)."""
    if os.path.exists(path):
        errors = validate_ledger(path)
        if errors:
            raise ManifestError("ledger validation failed: " + "; ".join(errors))
        with open(path, "r", encoding="utf-8") as fh:
            lines = fh.read().splitlines()
        for line in lines[1:]:
            if line.split("\t", 1)[0] == normalized_row["run_id"]:
                raise ManifestError("duplicate run_id in ledger: %r" % normalized_row["run_id"])


def append_result_row(path: str, row: Dict[str, Any]) -> None:
    """Append one immutable row to the TSV ledger, enforcing header/schema/duplicates."""
    normalized = _normalize_ledger_row(row)
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    existed = os.path.exists(path)
    fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o644)
    wrote = False
    try:
        _flock(fd, True)
        raw = _read_all_fd(fd)
        if raw:
            try:
                text = raw.decode("utf-8")
            except UnicodeDecodeError:
                raise ManifestError("ledger is not valid UTF-8") from None
            errors = _validate_ledger_text(text)
            if errors:
                raise ManifestError("ledger validation failed: " + "; ".join(errors))
            if not text.endswith("\n"):
                raise ManifestError("ledger must end with a newline before append")
            for line in text.splitlines()[1:]:
                if line.split("\t", 1)[0] == normalized["run_id"]:
                    raise ManifestError("duplicate run_id in ledger: %r" % normalized["run_id"])
            payload = ("\t".join(normalized[col] for col in LEDGER_COLUMNS) + "\n").encode("utf-8")
        else:
            payload = (
                LEDGER_HEADER + "\n" + "\t".join(normalized[col] for col in LEDGER_COLUMNS) + "\n"
            ).encode("utf-8")
        os.lseek(fd, 0, os.SEEK_END)
        view = memoryview(payload)
        while view:
            written = os.write(fd, view)
            view = view[written:]
        wrote = True
        os.fsync(fd)
    except BaseException:
        # Never leave a partially created ledger behind on a failed first append.
        if not existed and not wrote:
            try:
                os.close(fd)
            finally:
                fd = -1
            try:
                os.unlink(path)
            except OSError:
                pass
        raise
    finally:
        if fd >= 0:
            _funlock(fd)
            os.close(fd)


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _json_option(value: Optional[str], option_name: str, default: Any) -> Any:
    if value is None:
        return default
    if value.startswith("@"):
        return load_json_file(value[1:], option_name)
    return json_loads_strict(value, option_name)


def _file_or_json_option(
    json_value: Optional[str], file_value: Optional[str], option_name: str, default: Any
) -> Any:
    if json_value is not None and file_value is not None:
        raise ManifestError("provide only one of --%s-json and --%s-file" % (option_name, option_name))
    if file_value is not None:
        return load_json_file(file_value, option_name)
    return _json_option(json_value, option_name, default)


def _cmd_hash_config(args: argparse.Namespace) -> int:
    results = [hash_config_file(path) for path in args.configs]
    print(json.dumps(results, indent=2, sort_keys=True, ensure_ascii=False))
    return 0


def _cmd_hash_file(args: argparse.Namespace) -> int:
    print(json.dumps([hash_file_entry(p) for p in args.files], indent=2, sort_keys=True))
    return 0


def _cmd_hash_tree(args: argparse.Namespace) -> int:
    print(json.dumps(hash_tree(args.directory), indent=2, sort_keys=True))
    return 0


def _cmd_capture_artifacts(args: argparse.Namespace) -> int:
    entries = capture_artifacts(args.directory)
    text = json.dumps(entries, indent=2, sort_keys=True)
    if args.out:
        data = (text + "\n").encode("utf-8")
        write_manifest_bytes(args.out, data)
        print(json.dumps({"out": args.out, "sha256": sha256_bytes(data), "count": len(entries)}, sort_keys=True))
    else:
        print(text)
    return 0


def _cmd_git_info(args: argparse.Namespace) -> int:
    print(json.dumps(collect_git_info(args.repo, args.submodule), indent=2, sort_keys=True))
    return 0


def _cmd_validate_manifest(args: argparse.Namespace) -> int:
    errors = validate_manifest_file(args.manifest)
    if errors:
        for err in errors:
            print("error: %s" % err, file=sys.stderr)
        return 1
    print("OK: manifest is valid")
    return 0


def _cmd_init_ledger(args: argparse.Namespace) -> int:
    init_ledger(args.ledger)
    print("OK: ledger initialized/validated at %s" % args.ledger)
    return 0


def _cmd_validate_ledger(args: argparse.Namespace) -> int:
    errors = validate_ledger(args.ledger)
    if errors:
        for err in errors:
            print("error: %s" % err, file=sys.stderr)
        return 1
    print("OK: ledger is valid")
    return 0


def _cmd_append_result(args: argparse.Namespace) -> int:
    manifest = load_manifest(args.manifest)
    errors = validate_manifest(manifest)
    if errors:
        raise ManifestError("manifest validation failed: " + "; ".join(errors))
    manifest_sha = sha256_file(args.manifest)
    row = row_from_manifest(
        manifest,
        args.manifest_display_path or args.manifest,
        manifest_sha,
        notes=args.notes or "",
        verdict=args.verdict,
    )
    append_result_row(args.ledger, row)
    print(json.dumps({"appended_run_id": manifest["run_id"], "ledger": args.ledger}, sort_keys=True))
    return 0


def _cmd_create_manifest(args: argparse.Namespace) -> int:
    if (args.eval_set_sha256 is None) == (args.eval_set_path is None):
        raise ManifestError("provide exactly one of --eval-set-sha256 and --eval-set-path")
    if args.eval_set_sha256 is not None:
        eval_sha = args.eval_set_sha256
        eval_path = None
    else:
        eval_sha = sha256_file(args.eval_set_path)
        eval_path = args.eval_set_path

    if args.out and os.path.exists(args.out):
        raise ManifestError("refusing to overwrite existing manifest: %r" % args.out)

    permission_policy = _file_or_json_option(
        args.permission_policy_json, args.permission_policy_file, "permission-policy", {"profile": "unspecified"}
    )
    sandbox = _file_or_json_option(args.sandbox_json, args.sandbox_file, "sandbox", {"profile": "unspecified"})
    decoding_params = _file_or_json_option(
        args.decoding_params_json, args.decoding_params_file, "decoding-params", {}
    )
    metrics = _file_or_json_option(args.metrics_json, args.metrics_file, "metrics", {})
    diagnostics = _file_or_json_option(
        args.diagnostics_json, args.diagnostics_file, "diagnostics", {}
    )
    for name, value in (
        ("decoding params", decoding_params),
        ("permission policy", permission_policy),
        ("sandbox", sandbox),
        ("metrics", metrics),
        ("diagnostics", diagnostics),
    ):
        if not isinstance(value, dict):
            raise ManifestError("%s must be a JSON object" % name)

    prompt_config = None
    prompt_source = None
    if args.prompt_config_json is not None and args.prompt_config_path is not None:
        raise ManifestError("provide only one of --prompt-config-json and --prompt-config-path")
    if args.prompt_config_json is not None:
        prompt_config = json_loads_strict(args.prompt_config_json, "prompt config")
        prompt_source = "inline"
    elif args.prompt_config_path is not None:
        prompt_config = None

    artifact_sources = None
    if args.artifact_source:
        artifact_sources = []
        for spec in args.artifact_source:
            if os.path.exists(spec) or "=" not in spec:
                source, prefix = spec, ""
            else:
                source, prefix = spec.split("=", 1)
                if not source:
                    raise ManifestError("artifact source must not be empty")
            artifact_sources.append((source, prefix))

    manifest = build_manifest(
        run_id=args.run_id,
        experiment_id=args.experiment_id,
        phase=args.phase,
        track=args.track or "",
        notes=args.notes or "",
        status=args.status,
        config_path=args.config,
        eval_task_set_id=args.eval_set_id,
        eval_task_set_sha256=eval_sha,
        eval_path=eval_path,
        model_id=args.model_id,
        endpoint_base_url=args.endpoint_base_url or "",
        decoding_params=decoding_params,
        prompt_config_path=args.prompt_config_path,
        prompt_config=prompt_config,
        prompt_config_source=prompt_source,
        harness_version=args.harness_version,
        start_utc=args.start_utc,
        end_utc=args.end_utc,
        parent_repo=args.parent_repo,
        submodule_rel=args.submodule_path,
        adapter_name=args.adapter_name,
        adapter_version=args.adapter_version or "",
        adapter_sha256=args.adapter_sha256,
        runtime_name=args.runtime_name,
        runtime_version=args.runtime_version,
        runtime_sha256=args.runtime_sha256,
        permission_policy=permission_policy,
        sandbox=sandbox,
        verdict=args.verdict or "",
        failure_classification=args.failure_classification or "",
        terminal_diagnostics=diagnostics,
        metrics=metrics,
        artifacts_root=args.artifacts,
        artifact_sources=artifact_sources,
    )
    data = serialize_manifest(manifest)
    manifest_sha = sha256_bytes(data)

    row = None
    if args.ledger:
        display_path = args.manifest_display_path or args.out
        row = row_from_manifest(
            manifest, display_path, manifest_sha, notes=args.notes or "", verdict=args.verdict
        )
        _precheck_ledger_append(args.ledger, row)

    write_manifest_bytes(args.out, data)
    if args.ledger and row is not None:
        append_result_row(args.ledger, row)
    print(
        json.dumps(
            {
                "manifest_path": args.out,
                "manifest_sha256": manifest_sha,
                "run_id": manifest["run_id"],
                "ledger": args.ledger,
            },
            sort_keys=True,
        )
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="run_manifest.py",
        description="GKH experiment run manifest, artifact hashing, and results ledger tooling.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("version", help="print harness version")
    p.set_defaults(func=lambda a: (print(HARNESS_VERSION), 0)[1])

    p = sub.add_parser("hash-config", help="hash JSON config files (raw bytes + canonical JSON)")
    p.add_argument("configs", nargs="+", help="JSON config file paths")
    p.set_defaults(func=_cmd_hash_config)

    p = sub.add_parser("hash-file", help="hash files with size and sha256")
    p.add_argument("files", nargs="+")
    p.set_defaults(func=_cmd_hash_file)

    p = sub.add_parser("hash-tree", help="compute deterministic aggregate hash of a directory")
    p.add_argument("directory")
    p.set_defaults(func=_cmd_hash_tree)

    p = sub.add_parser("capture-artifacts", help="capture artifacts directory to JSON metadata")
    p.add_argument("directory")
    p.add_argument("--out", help="write artifact JSON list immutably to this path")
    p.set_defaults(func=_cmd_capture_artifacts)

    p = sub.add_parser("git-info", help="inspect parent repo and submodule git state")
    p.add_argument("--repo", default=".")
    p.add_argument("--submodule", default="grounded-kernel", help="submodule path relative to repo")
    p.set_defaults(func=_cmd_git_info)

    p = sub.add_parser("validate-manifest", help="validate a run manifest against required fields")
    p.add_argument("manifest")
    p.set_defaults(func=_cmd_validate_manifest)

    p = sub.add_parser("init-ledger", help="create header-only results.tsv if absent; validate if present")
    p.add_argument("ledger")
    p.set_defaults(func=_cmd_init_ledger)

    p = sub.add_parser("validate-ledger", help="validate results.tsv header, rows, duplicates, secrets")
    p.add_argument("ledger")
    p.set_defaults(func=_cmd_validate_ledger)

    p = sub.add_parser("append-result", help="append a manifest summary row to results.tsv")
    p.add_argument("--manifest", required=True)
    p.add_argument("--ledger", required=True)
    p.add_argument("--manifest-display-path", help="path string recorded in the ledger row")
    p.add_argument("--notes", default="")
    p.add_argument("--verdict")
    p.set_defaults(func=_cmd_append_result)

    p = sub.add_parser("create-manifest", help="create, validate, and immutably write a run manifest")
    p.add_argument("--run-id", required=True)
    p.add_argument("--experiment-id", required=True)
    p.add_argument("--phase", required=True)
    p.add_argument("--track", default="")
    p.add_argument("--status", required=True, choices=STATUSES)
    p.add_argument("--config", required=True, help="JSON experiment config file")
    p.add_argument("--eval-set-id", required=True)
    p.add_argument("--eval-set-sha256", help="eval task-set sha256 (or use --eval-set-path)")
    p.add_argument("--eval-set-path", help="eval task-set file to hash (or use --eval-set-sha256)")
    p.add_argument("--model-id", required=True)
    p.add_argument("--endpoint-base-url", default="", help="base URL without credentials/query")
    p.add_argument("--decoding-params-json", help="JSON object string or @file")
    p.add_argument("--decoding-params-file", help="JSON file with decoding params")
    p.add_argument("--prompt-config-path", help="JSON prompt/budget config file")
    p.add_argument("--prompt-config-json", help="inline JSON prompt/budget config")
    p.add_argument("--harness-version", default=HARNESS_VERSION)
    p.add_argument("--start-utc", help="UTC ISO-8601 timestamp (default: now)")
    p.add_argument("--end-utc", help="UTC ISO-8601 timestamp (default: now)")
    p.add_argument("--parent-repo", default=".")
    p.add_argument("--submodule-path", default="grounded-kernel")
    p.add_argument("--adapter-name", default="python-oracle")
    p.add_argument("--adapter-version", default="", help="default: submodule SHA or 'unversioned'")
    p.add_argument("--adapter-sha256")
    p.add_argument("--runtime-name", default="python")
    p.add_argument("--runtime-version", default=None, help="default: local Python version")
    p.add_argument("--runtime-sha256")
    p.add_argument("--permission-policy-json", help="JSON object string or @file")
    p.add_argument("--permission-policy-file")
    p.add_argument("--sandbox-json", help="JSON object string or @file")
    p.add_argument("--sandbox-file")
    p.add_argument("--metrics-json", help="JSON object string or @file")
    p.add_argument("--metrics-file")
    p.add_argument("--diagnostics-json", help="JSON object string or @file")
    p.add_argument("--diagnostics-file")
    p.add_argument("--verdict", default="")
    p.add_argument("--failure-classification", default="")
    p.add_argument("--artifacts", help="artifacts directory to capture into the manifest")
    p.add_argument(
        "--artifact-source",
        action="append",
        default=[],
        metavar="SOURCE[=PREFIX]",
        help="repeatable file/directory artifact source, optionally namespaced under a relative POSIX PREFIX",
    )
    p.add_argument("--notes", default="")
    p.add_argument("--out", required=True, help="manifest output path (must not exist)")
    p.add_argument("--ledger", help="optionally append summary row to this TSV ledger")
    p.add_argument("--manifest-display-path", help="manifest path string recorded in ledger")
    p.set_defaults(func=_cmd_create_manifest)
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except ManifestError as exc:
        print("error: %s" % exc, file=sys.stderr)
        return 1
    except (OSError, ValueError) as exc:
        print("error: %s" % exc, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
