"""Tool registry: JSON schemas for the model + a dispatcher that enforces the
permissions, the settings rule, and the audit log.

dispatch() never raises: every failure becomes a string the model can read and
react to. Memory and web_research tools are added in M3/M4."""

from __future__ import annotations

import time
from typing import Callable

from ..permissions import SETTINGS_ERROR, SETTINGS_TOOL_RX, AuditLog, TurnState
from ..sandbox import Sandbox
from . import files, terminal

Emit = Callable[[dict], None]
Confirm = Callable[[str, str], bool]

# Tools whose output is untrusted outside content; using one taints the turn (M3).
UNTRUSTED_TOOLS = {"web_search", "open_url"}


def _fn(name: str, description: str, props: dict, required: list[str]) -> dict:
    return {"type": "function", "function": {
        "name": name, "description": description,
        "parameters": {"type": "object", "properties": props, "required": required}}}


_S = {"type": "string"}
TOOL_SCHEMAS = [
    _fn("run_command",
        "Run a shell command in the workspace folder and return its output. "
        "Use for running scripts, tests, git, listing, etc. Deleting is not allowed here: use delete_file.",
        {"command": _S}, ["command"]),
    _fn("read_file", "Read a text file (line-numbered). Relative paths are inside the workspace.",
        {"path": _S, "start_line": {"type": "integer"}, "max_lines": {"type": "integer"}}, ["path"]),
    _fn("write_file", "Create or overwrite a file with the given full content.",
        {"path": _S, "content": _S}, ["path", "content"]),
    _fn("edit_file",
        "Replace one exact, unique occurrence of `old` with `new` in a file. "
        "Read the file first and copy `old` exactly.",
        {"path": _S, "old": _S, "new": _S}, ["path", "old", "new"]),
    _fn("list_dir", "List the files in a directory.", {"path": _S}, []),
    _fn("delete_file",
        "Delete a file or folder by moving it to the Recycle Bin/Trash (restorable). "
        "This is the only way to delete.", {"path": _S}, ["path"]),
]
KNOWN = {t["function"]["name"] for t in TOOL_SCHEMAS}
_FILE_OPS = {"read_file": "read", "list_dir": "read", "write_file": "write",
             "edit_file": "write", "delete_file": "delete"}


def dispatch(name: str, args: dict, sb: Sandbox, *, emit: Emit | None = None,
             confirm: Confirm | None = None, timeout: int = 60,
             state: TurnState | None = None) -> str:
    state = state or TurnState()
    started = time.monotonic()
    info = {"how": "n/a", "reason": ""}
    result = _run(name, args, sb, emit, confirm, timeout, state, info)
    status = "error" if result.startswith("ERROR") else "ok"
    if sb.audit:
        sb.audit.record({"event": "tool", "tool": name, "args": AuditLog.summarize_args(args),
                         "decision": info["how"], "reason": info["reason"][:300], "status": status,
                         "tainted": state.tainted, "ms": int((time.monotonic() - started) * 1000)})
    return result


def _run(name, args, sb: Sandbox, emit, confirm, timeout, state, info) -> str:
    try:
        sb.perms.verify_unchanged(sb.audit)
    except PermissionError as e:
        info.update(how="tamper-refused", reason=str(e))
        return f"ERROR: blocked by sandbox - {e}"
    if name not in KNOWN:
        if SETTINGS_TOOL_RX.search(str(name)):
            info.update(how="denied", reason="attempt to change settings")
            return f"ERROR: {SETTINGS_ERROR}"
        return f"ERROR: unknown tool '{name}'. Available: {', '.join(sorted(KNOWN))}"
    if not isinstance(args, dict):
        return "ERROR: tool arguments must be an object"
    try:
        if name == "run_command":
            cmd = args.get("command")
            verdict = sb.check_command(cmd, state)
            ok, why, how = sb.authorize(verdict, confirm, str(cmd), state)
            info.update(how=how, reason=why or verdict.reason)
            if not ok:
                return f"ERROR: command not run - {why}"
            return terminal.run(cmd, sb.workspace, timeout=timeout, emit=emit)

        if name in _FILE_OPS:
            path = args.get("path", "." if name == "list_dir" else None)
            if path is None:
                return "ERROR: missing required argument 'path'"
            resolved = sb.resolve_path(path)  # raises PermissionError for bad/protected/outside paths
            verdict = sb.file_verdict(resolved, _FILE_OPS[name], state)
            ok, why, how = sb.authorize(verdict, confirm, f"{name} {resolved}", state)
            info.update(how=how, reason=why or verdict.reason)
            if not ok:
                return f"ERROR: {name} not done - {why}"
            if name == "read_file":
                return files.read_file(sb, path, args.get("start_line", 1), args.get("max_lines", 400))
            if name == "write_file":
                return files.write_file(sb, path, args["content"], emit)
            if name == "edit_file":
                return files.edit_file(sb, path, args["old"], args["new"], emit)
            if name == "delete_file":
                return files.delete_file(sb, path)
            return files.list_dir(sb, path)
    except PermissionError as e:
        info.update(how="denied", reason=str(e))
        return f"ERROR: blocked by sandbox - {e}"
    except files.ToolError as e:
        return f"ERROR: {e}"
    except KeyError as e:
        return f"ERROR: missing required argument {e}"
    except (OSError, ValueError, TypeError) as e:
        return f"ERROR: {type(e).__name__}: {e}"
    return f"ERROR: unhandled tool '{name}'"
