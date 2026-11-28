"""File tools. Every path goes through Sandbox.resolve_path (hard boundary).
Writes and edits emit a unified diff via `emit` so the UI code panel can show it (M2)."""

from __future__ import annotations

import difflib
from typing import Callable

from ..sandbox import Sandbox

MAX_READ_CHARS = 20_000
MAX_LIST_ENTRIES = 200


class ToolError(Exception):
    """Raised for expected failures; the message is returned to the model."""


def _diff(path: str, old: str, new: str) -> str:
    return "".join(difflib.unified_diff(old.splitlines(True), new.splitlines(True),
                                        f"a/{path}", f"b/{path}"))


def read_file(sb: Sandbox, path: str, start_line: int = 1, max_lines: int = 400) -> str:
    p = sb.resolve_path(path)
    if not p.is_file():
        raise ToolError(f"not a file: {path}")
    text = p.read_text(encoding="utf-8", errors="replace")
    lines = text.splitlines()
    start = max(1, int(start_line))
    chunk = lines[start - 1:start - 1 + int(max_lines)]
    out = "\n".join(f"{i}: {l}" for i, l in enumerate(chunk, start))
    if len(out) > MAX_READ_CHARS:
        out = out[:MAX_READ_CHARS] + "\n... [truncated; use start_line to read further]"
    elif start - 1 + len(chunk) < len(lines):
        out += f"\n... [{len(lines)} lines total; use start_line={start + len(chunk)} for more]"
    return out or "(empty file)"


def write_file(sb: Sandbox, path: str, content: str,
               emit: Callable[[dict], None] | None = None) -> str:
    p = sb.resolve_path(path)
    if p.is_dir():
        raise ToolError(f"is a directory: {path}")
    old = p.read_text(encoding="utf-8", errors="replace") if p.exists() else ""
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(content, encoding="utf-8", newline="\n")
    if emit:
        emit({"type": "code_edit", "path": str(path), "diff": _diff(str(path), old, content)})
    return f"wrote {len(content)} chars to {path}"


def edit_file(sb: Sandbox, path: str, old: str, new: str,
              emit: Callable[[dict], None] | None = None) -> str:
    p = sb.resolve_path(path)
    if not p.is_file():
        raise ToolError(f"not a file: {path}")
    if not old:
        raise ToolError("`old` must be non-empty")
    text = p.read_text(encoding="utf-8", errors="replace")
    count = text.count(old)
    if count == 0:
        raise ToolError("`old` text not found; read the file again and copy it exactly")
    if count > 1:
        raise ToolError(f"`old` matches {count} places; include more surrounding lines to make it unique")
    updated = text.replace(old, new, 1)
    p.write_text(updated, encoding="utf-8", newline="\n")
    if emit:
        emit({"type": "code_edit", "path": str(path), "diff": _diff(str(path), text, updated)})
    return f"edited {path}"


def list_dir(sb: Sandbox, path: str = ".") -> str:
    p = sb.resolve_path(path)
    if not p.is_dir():
        raise ToolError(f"not a directory: {path}")
    entries = sorted(p.iterdir(), key=lambda e: (not e.is_dir(), e.name.lower()))
    lines = [f"{e.name}/" if e.is_dir() else f"{e.name}  ({e.stat().st_size} bytes)"
             for e in entries[:MAX_LIST_ENTRIES]]
    if len(entries) > MAX_LIST_ENTRIES:
        lines.append(f"... {len(entries) - MAX_LIST_ENTRIES} more")
    return "\n".join(lines) or "(empty directory)"


def delete_file(sb: Sandbox, path: str) -> str:
    """Move a file or folder to the Recycle Bin / Trash (never a permanent delete)."""
    p = sb.resolve_path(path)
    if not p.exists():
        raise ToolError(f"does not exist: {path}")
    if any(p == f.path for f in sb.perms.folders) or p == sb.workspace:
        raise ToolError("refusing to delete a whole configured folder; delete items inside it")
    _send2trash(str(p))
    return f"moved to the Recycle Bin/Trash (restorable): {path}"


def _send2trash(path: str) -> None:
    import send2trash  # imported lazily; cross-platform (Recycle Bin on Windows, Trash on macOS)
    send2trash.send2trash(path)
