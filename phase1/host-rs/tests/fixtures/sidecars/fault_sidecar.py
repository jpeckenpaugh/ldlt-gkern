#!/usr/bin/env python3
"""Adversarial sidecar fixture for phase1/host-rs/tests/sidecar_faults.rs.

Invoked as:
    python3 fault_sidecar.py <mode> [grandchild_pid_file]

Modes:
  - stderr_flood: writes >192 KiB to stderr mid-request, then returns a valid result.
  - partial_json_eof: spawns a sleeping grandchild, emits a truncated JSON line, exits.
  - early_stdout_close: spawns a sleeping grandchild, closes stdout fd, keeps sleeping.
  - wait_for_sigkill: spawns a sleeping grandchild, writes its PID to pid_file, sleeps.
  - hang_ignore_sigterm: ignores SIGTERM, spawns a SIGTERM-ignoring grandchild, hangs.
  - oversized_line: emits >8 MiB on stdout without a newline to trigger framing error.
"""

import json
import os
import signal
import subprocess
import sys
import time


def spawn_grandchild(ignore_sigterm: bool = False) -> int:
    if ignore_sigterm:
        code = "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)"
    else:
        code = "import time; time.sleep(60)"
    proc = subprocess.Popen(
        [sys.executable, "-c", code],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return proc.pid


def write_pid_file(path: str, pid: int) -> None:
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(f"{pid}\n")
    os.replace(tmp, path)


def main() -> int:
    if len(sys.argv) < 2:
        return 2
    mode = sys.argv[1]
    pid_file = sys.argv[2] if len(sys.argv) > 2 else None

    line = sys.stdin.readline()
    if not line:
        return 0
    req = json.loads(line)
    req_id = req.get("id", 1)

    if mode == "stderr_flood":
        # 256 KiB (> 64 KiB STDERR_CAPTURE_CAP and > OS pipe buffer).
        chunk = b"E" * 4096
        for _ in range(64):
            os.write(2, chunk)
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {"ok": True, "flooded": True}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
        return 0

    if mode == "partial_json_eof":
        gc_pid = spawn_grandchild(ignore_sigterm=False)
        if pid_file:
            write_pid_file(pid_file, gc_pid)
        sys.stdout.write('{"jsonrpc":"2.0","id":1,"result":{"partial":')
        sys.stdout.flush()
        return 0

    if mode == "early_stdout_close":
        gc_pid = spawn_grandchild(ignore_sigterm=False)
        if pid_file:
            write_pid_file(pid_file, gc_pid)
        sys.stdout.flush()
        os.close(1)
        time.sleep(60)
        return 0

    if mode == "wait_for_sigkill":
        gc_pid = spawn_grandchild(ignore_sigterm=False)
        if pid_file:
            write_pid_file(pid_file, gc_pid)
        time.sleep(60)
        return 0

    if mode == "hang_ignore_sigterm":
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        gc_pid = spawn_grandchild(ignore_sigterm=True)
        if pid_file:
            write_pid_file(pid_file, gc_pid)
        time.sleep(60)
        return 0

    if mode == "oversized_line":
        # Exceeds MAX_LINE_BYTES (8_388_608) without newline.
        chunk = b"A" * 65536
        for _ in range(130):
            try:
                os.write(1, chunk)
            except BrokenPipeError:
                break
        return 0

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
