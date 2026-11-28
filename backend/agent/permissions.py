"""Permissions, audit log and per-turn state.

The user controls permissions in config/permissions.yaml. The agent can never
change them: the file lives in a protected path, it is loaded into memory once at
startup, and every tool call re-checks a fingerprint of the file. If something
modifies it, the original bytes are restored, the event is logged, and the tool
call is refused.

Levels:  off = refuse   ask = needs a human yes   allow = run
`auto_approve` turns every `ask` into a yes - except when the turn is tainted
(untrusted web content was read), the action is hard-denied, or the user already
declined something this turn.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import sys
import threading
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path

import yaml

LEVELS = ("off", "ask", "allow")
OPS = ("read", "write", "delete")
IS_WINDOWS = sys.platform == "win32"

SETTINGS_ERROR = ("you cannot change your own settings or permissions. Only the user can, "
                  "from outside the agent. Tell the user what you need and why.")
SETTINGS_TOOL_RX = re.compile(r"setting|permission|config|polic|sandbox|approve|auto_?approve|privilege", re.I)


def _level(value, default: str) -> str:
    # YAML 1.1 turns an unquoted `off` into False (and `on` into True). Accept the
    # former as "off"; refuse the latter, which is ambiguous (ask or allow?).
    if value is False:
        return "off"
    if value is True:
        raise ValueError("permission level `on`/`true` is ambiguous; write ask or allow")
    v = str(value).strip().lower() if value is not None else default
    if v not in LEVELS:
        raise ValueError(f"permission level must be one of {LEVELS}, got {value!r}")
    return v


@dataclass
class FolderRule:
    path: Path
    read: str = "allow"
    write: str = "allow"
    delete: str = "ask"

    def level(self, op: str) -> str:
        return getattr(self, op)


@dataclass
class Permissions:
    folders: list[FolderRule] = field(default_factory=list)
    terminal: str = "allow"   # allow = safe commands run freely; risky ones still ask
    git: str = "allow"        # allow = local git; push/force/reset --hard always ask
    web: str = "ask"          # enforced from M3
    downloads: str = "ask"    # enforced from M3
    auto_approve: bool = False
    protected: list[Path] = field(default_factory=list)
    source: Path | None = None
    _original: bytes | None = None
    _digest: str | None = None

    # ---- loading --------------------------------------------------------------
    @classmethod
    def load(cls, path: Path, root: Path, workspace: Path, extra_dirs: list[Path]) -> "Permissions":
        """Load permissions. A missing file means safe defaults: the workspace (and
        any `extra_dirs` from config.yaml) read/write, delete asks, nothing else."""
        protected = [root / "config", root / "backend", root / "logs", root / ".env",
                     root / ".git" / "hooks"]
        raw: dict = {}
        original = None
        if path.exists():
            original = path.read_bytes()
            raw = yaml.safe_load(original) or {}
        areas = raw.get("areas", {}) or {}
        folders = []
        for f in raw.get("folders", []) or []:
            p = Path(os.path.expanduser(str(f["path"])))
            p = p if p.is_absolute() else root / p
            folders.append(FolderRule(Path(os.path.realpath(p)), _level(f.get("read"), "allow"),
                                      _level(f.get("write"), "allow"), _level(f.get("delete"), "ask")))
        if not raw.get("folders"):
            for d in dict.fromkeys([workspace, *extra_dirs]):
                folders.append(FolderRule(Path(os.path.realpath(d))))
        perms = cls(
            folders=folders,
            terminal=_level(areas.get("terminal"), "allow"),
            git=_level(areas.get("git"), "allow"),
            web=_level(areas.get("web"), "ask"),
            downloads=_level(areas.get("downloads"), "ask"),
            auto_approve=bool(raw.get("auto_approve", False)),
            protected=[Path(os.path.realpath(p)) for p in protected],
            source=path, _original=original,
            _digest=hashlib.sha256(original).hexdigest() if original is not None else None,
        )
        return perms

    # ---- tamper detection --------------------------------------------------------
    def verify_unchanged(self, audit: "AuditLog | None" = None) -> None:
        """Raise PermissionError if the settings file no longer matches what was
        loaded; restore it from memory first."""
        if self.source is None:
            return
        try:
            now = hashlib.sha256(self.source.read_bytes()).hexdigest() if self.source.exists() else None
        except OSError:
            now = "unreadable"
        if now == self._digest:
            return
        restored = False
        try:
            if self._original is None:
                self.source.unlink(missing_ok=True)
            else:
                self.source.write_bytes(self._original)
            restored = True
        except OSError:
            pass
        if audit:
            audit.record({"event": "tamper", "file": str(self.source), "restored": restored})
        raise PermissionError("the permissions file was modified while running (restored from "
                              "memory). Refusing this action. " + SETTINGS_ERROR)

    # ---- queries -------------------------------------------------------------------
    def is_protected(self, resolved: Path) -> bool:
        r = os.path.normcase(str(resolved))
        for p in self.protected:
            b = os.path.normcase(str(p))
            if r == b or r.startswith(b.rstrip("\\/") + os.sep):
                return True
        return False

    def folder_for(self, resolved: Path) -> FolderRule | None:
        """Most specific configured folder containing `resolved`."""
        r = os.path.normcase(str(resolved))
        best, best_len = None, -1
        for f in self.folders:
            b = os.path.normcase(str(f.path))
            if (r == b or r.startswith(b.rstrip("\\/") + os.sep)) and len(b) > best_len:
                best, best_len = f, len(b)
        return best

    def summary(self) -> str:
        lines = [f"auto_approve: {self.auto_approve}",
                 f"terminal: {self.terminal}   git: {self.git}   web: {self.web}   downloads: {self.downloads}",
                 "folders:"]
        lines += [f"  {f.path}  read={f.read} write={f.write} delete={f.delete}" for f in self.folders]
        return "\n".join(lines)


@dataclass
class TurnState:
    """Per user-message state. Reset for every new message."""
    declined: bool = False   # the user said no to something this turn
    tainted: bool = False    # untrusted content (web) entered the context this turn


class AuditLog:
    """Append-only JSON-lines log of every action, including refused ones.
    File contents are never logged, only their length and a short hash."""

    def __init__(self, directory: Path):
        self.dir = Path(directory)
        self.session = uuid.uuid4().hex[:8]
        self._lock = threading.Lock()

    @staticmethod
    def summarize_args(args) -> dict:
        if not isinstance(args, dict):
            return {"_": str(args)[:100]}
        out = {}
        for k, v in args.items():
            if k in ("content", "old", "new") and isinstance(v, str):
                out[k] = {"len": len(v), "sha1": hashlib.sha1(v.encode("utf-8", "replace")).hexdigest()[:10]}
            else:
                out[k] = v if isinstance(v, (int, float, bool)) or v is None else str(v)[:300]
        return out

    def record(self, event: dict) -> None:
        event = {"ts": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "session": self.session, **event}
        try:
            self.dir.mkdir(parents=True, exist_ok=True)
            path = self.dir / f"audit-{time.strftime('%Y%m%d')}.jsonl"
            with self._lock, open(path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(event, ensure_ascii=False) + "\n")
        except OSError:
            pass  # never let logging take the agent down
