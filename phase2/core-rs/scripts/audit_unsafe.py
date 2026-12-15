#!/usr/bin/env python3
"""Unsafe / allow-attribute audit for phase2/core-rs sources (stdlib only).

Rules (PARITY_CONTRACT §5.1, README §4 gate 6):
  * `unsafe` code is confined to `src/sqlite.rs` (SQLite FFI) and the
    documented `libc::kill(-pid, SIGKILL)` process-group teardown calls in
    `src/receipts.rs` and `src/bridge.rs`.
  * Every `unsafe { ... }` block / `unsafe fn` has a `// SAFETY:` comment
    within the 5 preceding lines (or on the same line).
  * Crate root declares `#![deny(unsafe_op_in_unsafe_fn)]`.
  * No blanket `#![allow(...)]`, and every `#[allow(...)]` carries a
    `reason = "..."` (the audit banned-pattern rule forbids bare allows).

Exit codes: 0 pass, 1 audit failure, 2 missing/unreadable source tree.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Dict, List, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_SRC = SCRIPT_DIR.parent / "src"


def mask_rust(src: str) -> str:
    """Replace comments and string/char literal contents with spaces, keeping
    newlines and character offsets aligned for line-number lookups."""
    out = list(src)
    n = len(src)
    i = 0

    def blank(start: int, end: int) -> None:
        for k in range(start, min(end, n)):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        ch = src[i]
        # line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            j = src.find("\n", i)
            if j == -1:
                j = n
            blank(i, j)
            i = j
            continue
        # block comment (nested)
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        # raw string / raw byte string: r#"..."#, br#"..."#, rb#"..."#
        raw_prefix = None
        for p in ("br", "rb", "r"):
            if src.startswith(p, i):
                k = i + len(p)
                hashes = 0
                while k < n and src[k] == "#":
                    hashes += 1
                    k += 1
                if k < n and src[k] == '"':
                    raw_prefix = (k + 1, hashes)
                    break
        if raw_prefix is not None:
            start_content, hashes = raw_prefix
            closing = '"' + "#" * hashes
            j = src.find(closing, start_content)
            end = n if j == -1 else j + len(closing)
            blank(i, end)
            i = end
            continue
        # byte/normal string
        if ch == '"' or (ch in ("b",) and i + 1 < n and src[i + 1] == '"'):
            start = i
            j = i + (2 if ch == "b" else 1)
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            blank(start, j)
            i = j
            continue
        # char literal (not lifetime): 'x', '\n', '\u{...}'
        if ch == "'":
            if i + 2 < n and src[i + 1] not in ("\\", "\n") and src[i + 2] == "'":
                blank(i, i + 3)
                i += 3
                continue
            if i + 1 < n and src[i + 1] == "\\":
                j = src.find("'", i + 2)
                if j != -1 and j - i <= 12 and "\n" not in src[i:j]:
                    blank(i, j + 1)
                    i = j + 1
                    continue
        i += 1
    return "".join(out)


def line_of_offset(src: str, offset: int) -> int:
    return src.count("\n", 0, offset) + 1


def has_safety_comment(raw_lines: List[str], line_no: int, lookback: int = 5) -> bool:
    lo = max(1, line_no - lookback)
    hi = min(len(raw_lines), line_no)
    for ln in range(lo, hi + 1):
        if "SAFETY:" in raw_lines[ln - 1]:
            return True
    return False


def audit(src_dir: Path) -> Tuple[List[str], List[str]]:
    errors: List[str] = []
    report: List[str] = []
    if not src_dir.is_dir():
        return [f"source directory not found: {src_dir}"], report
    rs_files = sorted(src_dir.rglob("*.rs"))
    if not rs_files:
        return [f"no .rs files under {src_dir}"], report

    lib_rs = src_dir / "lib.rs"
    lib_text = lib_rs.read_text(encoding="utf-8") if lib_rs.is_file() else ""
    if "#![deny(unsafe_op_in_unsafe_fn)]" not in lib_text:
        errors.append(
            "lib.rs missing crate attribute #![deny(unsafe_op_in_unsafe_fn)]"
        )

    unsafe_counts: Dict[str, int] = {}
    for path in rs_files:
        rel = str(path.relative_to(src_dir))
        try:
            text = path.read_text(encoding="utf-8")
        except OSError as exc:
            errors.append(f"{rel}: cannot read: {exc}")
            continue
        masked = mask_rust(text)
        raw_lines = text.splitlines()

        # -- unsafe scan ----------------------------------------------------
        occurrences = [m.start() for m in re.finditer(r"\bunsafe\b", masked)]
        if occurrences:
            unsafe_counts[rel] = len(occurrences)
        if occurrences and rel not in ("sqlite.rs", "receipts.rs", "bridge.rs"):
            for off in occurrences:
                lineno = line_of_offset(masked, off)
                errors.append(
                    f"{rel}:{lineno}: unsafe is only allowed in sqlite.rs and "
                    "the documented libc::kill blocks in receipts.rs/bridge.rs"
                )
            continue

        if rel == "sqlite.rs":
            for off in occurrences:
                lineno = line_of_offset(masked, off)
                line_start = masked.rfind("\n", 0, off) + 1
                line_end = masked.find("\n", off)
                if line_end == -1:
                    line_end = len(masked)
                code_line = masked[line_start:line_end]
                # FFI function pointer types / extern type aliases are not blocks.
                if re.search(r"unsafe\s+extern\b", masked[off : off + 80]):
                    continue
                if re.search(r"unsafe\s+fn\b", masked[off : off + 40]):
                    if not has_safety_comment(raw_lines, lineno):
                        errors.append(
                            f"{rel}:{lineno}: unsafe fn lacks a preceding "
                            "// SAFETY: comment"
                        )
                    continue
                if re.search(r"unsafe\s+(impl|trait)\b", masked[off : off + 60]):
                    errors.append(
                        f"{rel}:{lineno}: unsafe impl/trait is outside the "
                        "documented FFI allowance"
                    )
                    continue
                # unsafe block
                if not has_safety_comment(raw_lines, lineno):
                    errors.append(
                        f"{rel}:{lineno}: unsafe block lacks a preceding "
                        "// SAFETY: comment"
                    )
            report.append(
                f"{rel}: {len(occurrences)} unsafe occurrence(s) (SQLite FFI)"
            )

        if rel in ("receipts.rs", "bridge.rs"):
            for off in occurrences:
                lineno = line_of_offset(masked, off)
                # include up to the next 3 lines in the documented-kill window
                pos = off
                for _ in range(3):
                    nxt = masked.find("\n", pos)
                    if nxt == -1:
                        pos = len(masked)
                        break
                    pos = nxt + 1
                code_window = masked[off:pos]
                if re.search(r"unsafe\s+(fn|impl|trait)\b", masked[off : off + 60]):
                    errors.append(
                        f"{rel}:{lineno}: unsafe fn/impl/trait not allowed in "
                        f"{rel} (only documented libc::kill blocks)"
                    )
                    continue
                if "libc::kill" not in code_window:
                    errors.append(
                        f"{rel}:{lineno}: unsafe in {rel} must be a documented "
                        "libc::kill(-pid, SIGKILL) process-group teardown block"
                    )
                    continue
                if not has_safety_comment(raw_lines, lineno):
                    errors.append(
                        f"{rel}:{lineno}: libc::kill unsafe block lacks a "
                        "preceding // SAFETY: comment"
                    )
            report.append(
                f"{rel}: {len(occurrences)} unsafe occurrence(s) "
                "(documented libc::kill)"
            )

        # -- allow attribute scan ------------------------------------------
        for m in re.finditer(r"#!\[allow\s*\(", masked):
            lineno = line_of_offset(masked, m.start())
            errors.append(
                f"{rel}:{lineno}: blanket inner #![allow(...)] is forbidden"
            )
        for m in re.finditer(r"#\[allow\s*\(", masked):
            lineno = line_of_offset(masked, m.start())
            # attribute ends at the matching ')' (search until ']' within 2000 chars)
            end = masked.find("]", m.start())
            if end == -1:
                end = min(len(masked), m.start() + 2000)
            attr_text = masked[m.start() : end + 1]
            if not re.search(r"reason\s*=", attr_text):
                errors.append(
                    f"{rel}:{lineno}: #[allow(...)] must carry reason = \"...\""
                )

    total_unsafe = sum(unsafe_counts.values())
    report.append(f"total unsafe occurrences: {total_unsafe}")
    return errors, report


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Unsafe/source audit for core-rs")
    parser.add_argument("--src-dir", default=str(DEFAULT_SRC))
    ns = parser.parse_args(argv)
    src_dir = Path(ns.src_dir)
    if not src_dir.is_dir():
        print(f"AUDIT UNSAFE ERROR: source dir not found: {src_dir}", file=sys.stderr)
        return 2
    errors, report = audit(src_dir)
    for line in report:
        print(line)
    if errors:
        print(f"AUDIT UNSAFE FAIL: {len(errors)} finding(s)")
        for err in errors:
            print(f"  - {err}")
        return 1
    print("AUDIT UNSAFE PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
