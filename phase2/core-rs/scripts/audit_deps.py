#!/usr/bin/env python3
"""Offline dependency/license audit for phase2/core-rs (stdlib only).

Runs `cargo metadata --locked --offline --format-version 1
--filter-platform <host>` (or audits a supplied metadata JSON file) and
asserts:

  * direct dependencies match the pinned Phase 2 list (README §2.1);
  * no sqlite/rusqlite/sqlx/diesel crate is present anywhere;
  * every non-workspace crate comes from the local registry cache
    (`registry+...`), no git or path escapes;
  * every non-workspace crate has a license expression that is present and
    allowed under a permissive SPDX allowlist;
  * licenses reported by metadata are not in a denied list (GPL/AGPL/etc).

Exit codes: 0 audit passed; 1 audit failed (including metadata failure);
2 usage/input error.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_MANIFEST = SCRIPT_DIR.parent / "Cargo.toml"

ALLOWED_LICENSES: Set[str] = {
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Unicode-3.0",
    "Zlib",
    "MPL-2.0",
}
ALLOWED_EXCEPTIONS: Set[str] = {"LLVM-exception"}

DENIED_LICENSE_TOKENS = (
    "GPL",
    "AGPL",
    "LGPL",
    "SSPL",
    "BUSL",
    "Commons-Clause",
    "CC-BY-NC",
)

# Required direct deps and their pinned versions (README §2.1).
REQUIRED_DIRECT: Dict[str, str] = {
    "serde": "1.0.230",
    "serde_json": "1.0.157",
    "sha2": "0.10.9",
    "hex": "0.4.3",
    "libc": "0.2.191",
}
# Optional dependency explicitly allowed by README §2.1.
OPTIONAL_DIRECT: Dict[str, str] = {
    "thiserror": "1.0.69",
}
REQUIRED_DEV: Dict[str, str] = {
    "tempfile": "3.27.0",
}

FORBIDDEN_DEP_NAMES = {
    "rusqlite",
    "libsqlite3-sys",
    "sqlx",
    "sqlx-core",
    "diesel",
    "sqlite",
    "sqlite3",
    "sqlite3-sys",
}


# ---------------------------------------------------------------------------
# Minimal SPDX expression parser/evaluator
# ---------------------------------------------------------------------------

class SpdxParseError(Exception):
    pass


class _SpdxParser:
    def __init__(self, text: str):
        # Deprecated cargo slash form "MIT/Apache-2.0" means OR.
        normalized = text.replace("/", " OR ")
        tokens: List[str] = []
        current = ""
        for ch in normalized:
            if ch in "()":
                if current.strip():
                    tokens.append(current.strip())
                tokens.append(ch)
                current = ""
            elif ch.isspace():
                if current.strip():
                    tokens.append(current.strip())
                current = ""
            else:
                current += ch
        if current.strip():
            tokens.append(current.strip())
        self.tokens = tokens
        self.pos = 0

    def _peek(self) -> Optional[str]:
        return self.tokens[self.pos] if self.pos < len(self.tokens) else None

    def _take(self) -> str:
        tok = self._peek()
        if tok is None:
            raise SpdxParseError("unexpected end of expression")
        self.pos += 1
        return tok

    def parse(self) -> dict:
        node = self._parse_or()
        if self._peek() is not None:
            raise SpdxParseError(f"unexpected token {self._peek()!r}")
        return node

    def _parse_or(self) -> dict:
        node = self._parse_and()
        while self._peek() == "OR":
            self._take()
            right = self._parse_and()
            node = {"op": "or", "left": node, "right": right}
        return node

    def _parse_and(self) -> dict:
        node = self._parse_with()
        while self._peek() == "AND":
            self._take()
            right = self._parse_with()
            node = {"op": "and", "left": node, "right": right}
        return node

    def _parse_with(self) -> dict:
        node = self._parse_atom()
        while self._peek() == "WITH":
            self._take()
            exc = self._take()
            if exc in ("AND", "OR", "WITH", "(", ")"):
                raise SpdxParseError(f"invalid exception {exc!r}")
            node = {"op": "with", "license": node, "exception": exc}
        return node

    def _parse_atom(self) -> dict:
        tok = self._take()
        if tok == "(":
            node = self._parse_or()
            if self._take() != ")":
                raise SpdxParseError("expected ')'")
            return node
        if tok in ("AND", "OR", "WITH", ")"):
            raise SpdxParseError(f"unexpected token {tok!r}")
        return {"op": "license", "id": tok}


def _eval_spdx(node: dict, allowed: Set[str], exceptions: Set[str]) -> bool:
    op = node["op"]
    if op == "license":
        return node["id"] in allowed
    if op == "or":
        return _eval_spdx(node["left"], allowed, exceptions) or _eval_spdx(
            node["right"], allowed, exceptions
        )
    if op == "and":
        return _eval_spdx(node["left"], allowed, exceptions) and _eval_spdx(
            node["right"], allowed, exceptions
        )
    if op == "with":
        return _eval_spdx(node["license"], allowed, exceptions) and (
            node["exception"] in exceptions
        )
    raise SpdxParseError(f"unknown node op {op!r}")


def _license_ids(node: dict) -> List[str]:
    op = node["op"]
    if op == "license":
        return [node["id"]]
    if op == "or" or op == "and":
        return _license_ids(node["left"]) + _license_ids(node["right"])
    if op == "with":
        return _license_ids(node["license"]) + [node["exception"]]
    return []


def evaluate_license(expr: str) -> Tuple[bool, bool, Optional[str]]:
    """Returns (allowed, denied_token_present, error)."""
    try:
        ast = _SpdxParser(expr).parse()
    except SpdxParseError as exc:
        return False, False, str(exc)
    ids = _license_ids(ast)
    denied = any(
        token in lic.upper() or lic.upper().startswith(token)
        for lic in ids
        for token in DENIED_LICENSE_TOKENS
    )
    allowed = _eval_spdx(ast, ALLOWED_LICENSES, ALLOWED_EXCEPTIONS)
    return allowed, denied, None


# ---------------------------------------------------------------------------
# Metadata loading and checks
# ---------------------------------------------------------------------------

def host_target() -> Optional[str]:
    try:
        proc = subprocess.run(
            ["rustc", "-vV"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=30,
        )
    except Exception:
        return None
    if proc.returncode != 0:
        return None
    for line in proc.stdout.splitlines():
        if line.startswith("host:"):
            return line.split(":", 1)[1].strip()
    return None


def load_metadata(manifest: Path, filter_platform: bool) -> Tuple[Optional[dict], Optional[str], str]:
    cmd = [
        "cargo",
        "metadata",
        "--manifest-path",
        str(manifest),
        "--locked",
        "--offline",
        "--format-version",
        "1",
    ]
    if filter_platform:
        host = host_target()
        if host:
            cmd.extend(["--filter-platform", host])
    try:
        proc = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=120,
        )
    except OSError as exc:
        return None, f"failed to run cargo metadata: {exc}", " ".join(cmd)
    if proc.returncode != 0:
        return (
            None,
            f"cargo metadata failed rc={proc.returncode}: {proc.stderr.strip()[-1000:]}",
            " ".join(cmd),
        )
    try:
        return json.loads(proc.stdout), None, " ".join(cmd)
    except Exception as exc:
        return None, f"cargo metadata returned invalid JSON: {exc}", " ".join(cmd)


def audit_metadata(meta: dict) -> Tuple[List[str], List[str]]:
    """Returns (errors, summary_lines)."""
    errors: List[str] = []
    summary: List[str] = []
    packages = meta.get("packages")
    if not isinstance(packages, list):
        return ["metadata has no packages list"], summary

    resolve = meta.get("resolve") or {}
    root_id = resolve.get("root")
    workspace_members = set(meta.get("workspace_members") or [])
    root_pkg = None
    for pkg in packages:
        if pkg.get("id") == root_id or (
            isinstance(pkg.get("id"), str)
            and "gkh-core-rs" in pkg.get("id", "")
            and pkg.get("source") is None
        ):
            root_pkg = pkg
            break
    if root_pkg is None:
        root_candidates = [p for p in packages if p.get("source") is None]
        if len(root_candidates) == 1:
            root_pkg = root_candidates[0]
        elif root_candidates:
            # workspace member path package(s): pick gkh-core-rs
            for p in root_candidates:
                if p.get("name") == "gkh-core-rs":
                    root_pkg = p
                    break
    if root_pkg is None:
        errors.append("workspace root package gkh-core-rs not found in metadata")
        root_id = None
    else:
        root_id = root_pkg.get("id")
        summary.append(
            f"root package: {root_pkg.get('name')} {root_pkg.get('version')} "
            f"(source={root_pkg.get('source')})"
        )

    # Direct dependency checks (normal + dev; allow optional thiserror)
    if root_pkg is not None:
        direct_normal: Dict[str, str] = {}
        direct_dev: Dict[str, str] = {}
        for dep in root_pkg.get("dependencies") or []:
            name = dep.get("name")
            kind = dep.get("kind")
            req = dep.get("req")
            if kind in (None, "normal"):
                direct_normal[name] = req
            elif kind == "dev":
                direct_dev[name] = req
            elif kind == "build":
                errors.append(f"unexpected build dependency: {name} {req}")
        actual_versions = {
            p.get("name"): p.get("version") for p in packages
        }
        allowed_direct_names = set(REQUIRED_DIRECT) | set(OPTIONAL_DIRECT)
        for name, req in sorted(direct_normal.items()):
            if name not in allowed_direct_names:
                errors.append(
                    f"unexpected direct dependency {name!r} (req {req!r}); "
                    f"allowed={sorted(allowed_direct_names)}"
                )
                continue
            expected_version = (
                REQUIRED_DIRECT.get(name) or OPTIONAL_DIRECT.get(name)
            )
            if req != f"={expected_version}":
                errors.append(
                    f"direct dependency {name} req must be '={expected_version}', "
                    f"got {req!r}"
                )
            actual = actual_versions.get(name)
            if actual != expected_version:
                errors.append(
                    f"direct dependency {name} resolved version {actual!r} "
                    f"!= pinned {expected_version!r}"
                )
        for name in REQUIRED_DIRECT:
            if name not in direct_normal:
                errors.append(f"missing required direct dependency {name}")
        for name, req in sorted(direct_dev.items()):
            if name not in REQUIRED_DEV:
                errors.append(
                    f"unexpected dev-dependency {name!r} (req {req!r}); "
                    f"allowed={sorted(REQUIRED_DEV)}"
                )
                continue
            expected_version = REQUIRED_DEV[name]
            if req != f"={expected_version}":
                errors.append(
                    f"dev-dependency {name} req must be '={expected_version}', "
                    f"got {req!r}"
                )
            actual = actual_versions.get(name)
            if actual != expected_version:
                errors.append(
                    f"dev-dependency {name} resolved version {actual!r} "
                    f"!= pinned {expected_version!r}"
                )
        for name in REQUIRED_DEV:
            if name not in direct_dev:
                errors.append(f"missing required dev-dependency {name}")

    # Every package: source, forbidden deps, license
    crates_checked = 0
    license_summary: List[str] = []
    non_root = [p for p in packages if p.get("id") != root_id]
    for pkg in sorted(non_root, key=lambda p: (p.get("name") or "", p.get("version") or "")):
        name = pkg.get("name", "<unknown>")
        version = pkg.get("version", "?")
        source = pkg.get("source")
        crates_checked += 1
        lower_name = str(name).lower()
        if lower_name in FORBIDDEN_DEP_NAMES or "sqlite" in lower_name:
            errors.append(
                f"forbidden sqlite-related crate present: {name} {version}"
            )
        if not isinstance(source, str) or not source.startswith("registry+"):
            errors.append(
                f"crate {name} {version} has non-registry/escaped source: {source!r}"
            )
        lic = pkg.get("license")
        lic_file = pkg.get("license_file")
        if not isinstance(lic, str) or not lic.strip():
            if lic_file:
                errors.append(
                    f"crate {name} {version} has license_file {lic_file!r} but no "
                    "SPDX license expression; add/verify license explicitly"
                )
            else:
                errors.append(f"crate {name} {version} has no license")
            continue
        allowed, denied, parse_err = evaluate_license(lic)
        if parse_err:
            errors.append(
                f"crate {name} {version} license {lic!r} parse error: {parse_err}"
            )
        elif denied:
            errors.append(
                f"crate {name} {version} license {lic!r} contains denied license"
            )
        elif not allowed:
            errors.append(
                f"crate {name} {version} license {lic!r} not in allowlist "
                f"{sorted(ALLOWED_LICENSES)}"
            )
        else:
            license_summary.append(f"{name} {version}: {lic}")

    # Check root package license presence is not required but report it.
    if root_pkg is not None:
        summary.append(
            f"root license field: {root_pkg.get('license')!r} "
            "(workspace package exempt from third-party license allowlist)"
        )
    summary.append(f"third-party crates audited: {crates_checked}")
    summary.extend(f"license OK: {line}" for line in license_summary)
    return errors, summary


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Offline Rust dependency/license audit")
    parser.add_argument("--manifest-path", default=str(DEFAULT_MANIFEST))
    parser.add_argument("--metadata-file", default=None, help="audit existing cargo metadata JSON")
    parser.add_argument(
        "--no-filter-platform",
        action="store_true",
        help="do not pass --filter-platform <host> to cargo metadata",
    )
    ns = parser.parse_args(argv)

    if ns.metadata_file:
        try:
            meta = json.loads(Path(ns.metadata_file).read_text(encoding="utf-8"))
            cmd_desc = f"metadata file {ns.metadata_file}"
        except Exception as exc:
            print(f"AUDIT DEPS ERROR: cannot read metadata file: {exc}", file=sys.stderr)
            return 2
    else:
        manifest = Path(ns.manifest_path)
        if not manifest.is_file():
            print(f"AUDIT DEPS ERROR: manifest not found: {manifest}", file=sys.stderr)
            return 2
        meta, err, cmd_desc = load_metadata(manifest, not ns.no_filter_platform)
        if err is not None:
            print(f"AUDIT DEPS FAIL: {err}")
            print(f"command: {cmd_desc}")
            return 1

    print(f"metadata source: {cmd_desc}")
    errors, summary = audit_metadata(meta)
    for line in summary:
        print(line)
    if errors:
        print(f"AUDIT DEPS FAIL: {len(errors)} finding(s)")
        for err in errors:
            print(f"  - {err}")
        return 1
    print("AUDIT DEPS PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
