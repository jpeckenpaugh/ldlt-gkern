"""Real security/static probes used by C49, C52 and C58.

- C49: launch Node with the contract's exact runner flags
  (`node --permission --allow-fs-read=<runtimes_dir>`) and verify that
  filesystem read/write, child-process and worker-thread access are denied with
  `ERR_ACCESS_DENIED` and produce no side effects. Network coverage is recorded
  as informational only; it never weakens the runner flags or the documented
  `vm` caveat.
- C52: verify honest security caveats exist in README/contract/EVAL_PLAN.
- C58: static runtime/host audits (no network/LLM crates, no runner subprocess
  escape APIs, permission flags, restricted globals markers).

These run actual `node`/filesystem checks; nothing here is simulated.
"""

from __future__ import annotations

import os
import re
import subprocess
from typing import Any, Dict, List, Optional, Tuple


def _minimal_env(home: str, tmpdir: str) -> Dict[str, str]:
    return {
        "PATH": "/usr/bin:/bin",
        "LC_ALL": "C",
        "LANG": "C",
        "TZ": "UTC",
        "HOME": home,
        "TMPDIR": tmpdir,
    }


def _node_probe(node: str, runtimes_dir: str, script: str,
                extra_args: List[str], workdir: str) -> Dict[str, Any]:
    home = os.path.join(workdir, "probe-home")
    tmpdir = os.path.join(workdir, "probe-tmp")
    os.makedirs(home, exist_ok=True)
    os.makedirs(tmpdir, exist_ok=True)
    argv = [node, "--permission", "--allow-fs-read=%s" % runtimes_dir,
            "-e", script] + extra_args
    try:
        proc = subprocess.run(
            argv,
            cwd=workdir,
            env=_minimal_env(home, tmpdir),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            universal_newlines=True,
            timeout=15,
        )
        return {
            "argv": argv,
            "returncode": proc.returncode,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
            "timed_out": False,
        }
    except subprocess.TimeoutExpired as exc:
        return {
            "argv": argv,
            "returncode": None,
            "stdout": (exc.stdout or b"").decode("utf-8", "replace")
            if isinstance(exc.stdout, bytes) else (exc.stdout or ""),
            "stderr": (exc.stderr or b"").decode("utf-8", "replace")
            if isinstance(exc.stderr, bytes) else (exc.stderr or ""),
            "timed_out": True,
        }
    except OSError as exc:
        return {
            "argv": argv,
            "returncode": -1,
            "stdout": "",
            "stderr": "cannot launch node: %s" % exc,
            "timed_out": False,
        }


def run_node_permission_probe(node: str, runtimes_dir: str,
                              workdir: str) -> Dict[str, Any]:
    """C49: exact-permission-flags probe; all four capabilities must be denied."""
    os.makedirs(workdir, exist_ok=True)
    workspace = os.path.join(workdir, "ws")
    os.makedirs(workspace, exist_ok=True)
    secret = os.path.join(workspace, "a.txt")
    with open(secret, "w", encoding="utf-8") as fh:
        fh.write("PROBE-SECRET\n")
    marker = os.path.join(workspace, "marker")
    target = os.path.join(workspace, "x")

    def denied(name: str, script: str, extra: List[str],
               side_effect_path: Optional[str] = None) -> Dict[str, Any]:
        result = _node_probe(node, runtimes_dir, script, extra, workdir)
        stderr = result["stderr"] or ""
        denied_ok = (
            result["returncode"] not in (0, None)
            and "ERR_ACCESS_DENIED" in stderr
        )
        side = False
        if side_effect_path and os.path.exists(side_effect_path):
            side = True
        return {
            "name": name,
            "denied": denied_ok,
            "side_effect": side,
            "returncode": result["returncode"],
            "stderr": stderr,
            "stderr_tail": stderr[-800:],
            "stdout": result["stdout"],
            "timed_out": result["timed_out"],
        }

    checks = [
        denied(
            "fs.readFileSync(workspace)",
            "const fs=require('fs');try{fs.readFileSync(process.argv[1],'utf8');"
            "console.log('READ_OK');process.exit(0)}catch(e){"
            "console.error((e.code||'')+':'+e.message);process.exit(3)}",
            [secret],
        ),
        denied(
            "fs.writeFileSync(workspace)",
            "const fs=require('fs');try{fs.writeFileSync(process.argv[1],'x');"
            "console.log('WRITE_OK');process.exit(0)}catch(e){"
            "console.error((e.code||'')+':'+e.message);process.exit(3)}",
            [target],
            side_effect_path=target,
        ),
        denied(
            "child_process.execSync",
            "try{require('child_process').execSync('touch %s');"
            "console.log('CP_OK');process.exit(0)}catch(e){"
            "console.error((e.code||'')+':'+e.message);process.exit(3)}"
            % marker.replace("'", ""),
            [],
            side_effect_path=marker,
        ),
        denied(
            "worker_threads.Worker",
            "try{const {Worker}=require('worker_threads');"
            "new Worker('1',{eval:true});console.log('W_OK');"
            "setTimeout(()=>process.exit(0),100)}catch(e){"
            "console.error((e.code||'')+':'+e.message);process.exit(3)}",
            [],
        ),
    ]

    # Informational only: Node's permission-model network coverage depends on
    # the Node build. Never used to weaken C47/C48 or the documented caveat.
    net = _node_probe(
        node, runtimes_dir,
        "try{require('net').connect(1,'127.0.0.1')"
        ".on('error',e=>{console.log('NET_ERR:'+(e.code||e.message));"
        "process.exit(0)});setTimeout(()=>{console.log('NET_DONE');"
        "process.exit(0)},700)}catch(e){"
        "console.log('NET_THROW:'+(e.code||e.message))}",
        [], workdir,
    )
    info = "rc=%r stdout=%r stderr=%r" % (
        net["returncode"], net["stdout"].strip(), net["stderr"].strip())

    return {
        "checks": checks,
        "network_informational": info,
        "node": node,
        "runtimes_dir": runtimes_dir,
        "flags": ["--permission", "--allow-fs-read=%s" % runtimes_dir],
    }


# ---------------------------------------------------------------------------
# Documentation caveat probe (C52)
# ---------------------------------------------------------------------------

DOC_REQUIREMENTS = {
    "CODE_MODE_CONTRACT.md": [
        "not a security boundary",
        "not os-sandboxed",
        "runner process's os user privileges",
    ],
    "README.md": [
        "not a security boundary",
        "not os-sandboxed",
        "runner user's os privileges",
    ],
    "eval/EVAL_PLAN.md": [
        "not a hard sandbox",
        "not os-sandboxed",
    ],
}


def documentation_probe(repo: str) -> Dict[str, Any]:
    report_phrases = [
        "Node vm is not a security boundary",
        "Python restricted globals are not OS containment",
        "Python code runs with the runner user's OS privileges",
    ]
    documents: Dict[str, bool] = {}
    details: Dict[str, List[str]] = {}
    for rel, needles in DOC_REQUIREMENTS.items():
        path = os.path.join(repo, "phase3", rel)
        try:
            with open(path, "r", encoding="utf-8") as fh:
                text = fh.read().lower()
        except OSError:
            documents[rel] = False
            details[rel] = ["missing document"]
            continue
        missing = [needle for needle in needles if needle not in text]
        documents[rel] = not missing
        details[rel] = missing
    return {
        "documents": documents,
        "details": details,
        "required_report_phrases": report_phrases,
    }


# ---------------------------------------------------------------------------
# Static audits (C58)
# ---------------------------------------------------------------------------

_FORBIDDEN_HOST_FLAGS = (
    "--allow-fs-write",
    "--allow-child-process",
    "--allow-worker",
    "--allow-wasi",
    "--allow-addons",
)

_NETWORK_CRATES = (
    "reqwest", "hyper", "ureq", "curl", "opensurf", "surf", "tokio-tungstenite",
    "openai", "anthropic", "llm", "tiktoken",
)


def _read_text(path: str) -> Optional[str]:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            return fh.read()
    except OSError:
        return None


def runtime_static_audit(repo: str, runtimes_dir: str) -> Dict[str, Any]:
    errors: List[str] = []
    js_path = os.path.join(runtimes_dir, "js_runner.js")
    py_path = os.path.join(runtimes_dir, "python_runner.py")
    js = _read_text(js_path)
    py = _read_text(py_path)
    if js is None:
        errors.append("missing js_runner.js")
    else:
        for needle in ("createContext", "codeGeneration", "strings", "wasm",
                       "permission_model", "process.permission"):
            if needle not in js:
                errors.append("js_runner.js missing %r" % needle)
        for pattern, label in (
            (r"require\(\s*['\"](?:child_process|worker_threads|net|http|https|dgram|tls)['\"]\s*\)",
             "forbidden runner module import"),
            (r"\bchild_process\b", "child_process reference"),
            (r"\bworker_threads\b", "worker_threads reference"),
        ):
            if re.search(pattern, js):
                errors.append("js_runner.js %s" % label)
        # Protocol stdout writes must be the only fd-1 writes; no raw model
        # output path (the vm console shim must route through k.console).
        if "k.console" not in js:
            errors.append("js_runner.js does not emit k.console notifications")
    if py is None:
        errors.append("missing python_runner.py")
    else:
        for needle in ("ForbiddenConstruct", "forbidden name", "dunder access",
                       "KernelCallError", "k.call", "k.console"):
            if needle not in py:
                errors.append("python_runner.py missing %r" % needle)
        for pattern, label in (
            (r"(?m)^\s*(?:import|from)\s+(?:subprocess|socket|http|urllib|ctypes|multiprocessing)\b",
             "forbidden runner import"),
            (r"\bchild_process\b", "child_process reference"),
        ):
            if re.search(pattern, py):
                errors.append("python_runner.py %s" % label)
        if "exec(" not in py and "exec (" not in py:
            errors.append("python_runner.py does not exec model code")
    return {
        "ok": not errors,
        "errors": errors,
        "files": {"js": js_path, "python": py_path},
    }


def host_static_audit(repo: str) -> Dict[str, Any]:
    host_dir = os.path.join(repo, "phase3", "host-rs")
    if not os.path.isdir(host_dir):
        return {"ok": False, "pending": True,
                "errors": ["phase3/host-rs not present"]}
    errors: List[str] = []
    cargo = _read_text(os.path.join(host_dir, "Cargo.toml"))
    if cargo is None:
        errors.append("missing Cargo.toml")
    else:
        lowered = cargo.lower()
        for crate in _NETWORK_CRATES:
            if re.search(r"(?m)^\s*%s\s*=" % re.escape(crate), lowered):
                errors.append("Cargo.toml declares forbidden dependency %r" % crate)
        if "gkh-core-rs" not in cargo:
            errors.append("Cargo.toml does not depend on gkh-core-rs")
    src_dir = os.path.join(host_dir, "src")
    sources: List[str] = []
    for dirpath, _dirnames, filenames in os.walk(src_dir):
        for name in filenames:
            if name.endswith(".rs"):
                text = _read_text(os.path.join(dirpath, name))
                if text is not None:
                    sources.append(text)
    if not sources:
        errors.append("host-rs/src has no Rust sources")
    joined = "\n".join(sources)
    if "--permission" not in joined:
        errors.append("host does not pass --permission to Node")
    for flag in _FORBIDDEN_HOST_FLAGS:
        if flag in joined:
            errors.append("host source references forbidden flag %r" % flag)
    if "UnsupportedFeature" not in joined:
        errors.append("host does not reject allow_plugins with UnsupportedFeature")
    for pattern, label in (
        (r"(?m)^\s*(?:use|extern crate)\s+(?:reqwest|hyper|ureq|curl|tokio)::",
         "network runtime dependency/use"),
        (r"\bCommand::new\(\s*['\"]node['\"]\s*\)", "node spawn without contract flags"),
    ):
        if re.search(pattern, joined):
            errors.append("host source has %s" % label)
    return {"ok": not errors, "errors": errors, "pending": False}


def no_runner_subprocess_escape(repo: str, runtimes_dir: str) -> bool:
    """Convenience predicate used by C58; details come from runtime audit."""
    return runtime_static_audit(repo, runtimes_dir)["ok"]
