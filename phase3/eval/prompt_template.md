# GKH Phase 3 code-mode task prompt

You are working inside an isolated repository snapshot. Solve the task by
investigating files and applying changes. Every kernel effect (read, write,
patch, edit, exec, search, status, audit) must go through the `k` API. You may
emit at most one code block per turn; the host extracts and executes it.

{{LANGUAGE}}

## Verbs (identical for both conditions)

Only these verbs exist; all arguments are named (no positional arguments):

| verb | required | optional (default) |
| :--- | :--- | :--- |
| `k.read(path, ...)` | `path` | `start`, `end`, `start_line`, `end_line`, `budget` |
| `k.write(path, content, ...)` | `path`, `content` | `overwrite` (true), `budget` |
| `k.patch(path, target, replacement, ...)` | `path`, `target`, `replacement` | `budget` |
| `k.edit(path, ...)` | `path` | `search`, `replace`, `target`, `replacement`, `budget` |
| `k.exec(cmd, ...)` | `cmd` (string or argv list) | `timeout`, `budget` |
| `k.search(pattern, ...)` | `pattern` | `path` ("."), `include_tests` (false), `context_lines` (0), `budget` |
| `k.status(...)` | — | `budget` |
| `k.audit_deliverables(path, ...)` | `path` | `claims`, `scan_scope`, `budget` |

## Response view (identical for both conditions)

Every call returns an object with `ok`, `verb`, `payload`, `receipts`,
`token_estimate`, `estimate_method`, `budget`, `truncated`, and `provenance`.
`ok` is true unless `payload.error` is truthy. Uncaught kernel errors are
reported as class, message, and execution phase.

## Task

{{TASK}}

{{ANSWER_INSTRUCTION}}

## Rules

- Print/emit the observations you need explicitly; a bare final expression is
  not auto-observed.
- Do not use network access, LLM calls, or capabilities outside the listed
  verbs. All writes are confined to the workspace.
- When the task is solved, reply with the single word DONE. If the task cannot
  be determined from the repository, reply with the single word UNKNOWN.
- Do not claim DONE unless you verified the result with the workspace tools.
