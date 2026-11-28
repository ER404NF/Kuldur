"""Safety gate. Everything the agent does to the system passes through here.

Files: strict. A path must resolve (symlinks/junctions followed) inside a folder
the user configured in permissions.yaml, and never inside a protected path
(Forge's own config, code and logs). The per-folder read/write/delete level
decides allow / ask / refuse.

Terminal: a guard rail, NOT a security boundary. A shell can do things no
pattern list anticipates (`python -c`, encoded PowerShell, ...), so we:
  * run with cwd = workspace,
  * hard-deny a few never-useful commands and every delete command (deletes go
    through the delete_file tool, which uses the Recycle Bin / Trash),
  * deny anything that names Forge's own settings, code or logs,
  * ask on risky commands and on paths outside the configured folders.
For real isolation run Forge under a restricted OS user or a VM.

Untrusted content (web pages) taints the turn: afterwards writes, deletes and
non-read-only commands need a human yes, even in auto-approve mode.
"""

from __future__ import annotations

import os
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

from .permissions import (IS_WINDOWS, SETTINGS_ERROR, AuditLog, FolderRule, Permissions,
                          TurnState)

# Confirmed (unless the user turned auto-approve on and the turn is clean).
DEFAULT_RISKY = [
    "format", "shutdown", "stop-computer", "restart-computer",
    "invoke-expression", "iex", "invoke-webrequest", "iwr", "irm", "invoke-restmethod",
    "curl", "wget", "start-process", "reg", "regedit", "setx", "schtasks", "sc",
    "net", "taskkill", "stop-process", "git push", "pip install", "npm install",
    "move-item", "mv", "move", "set-executionpolicy", "powershell", "pwsh", "cmd",
    "sudo", "su", "chmod", "chown", "launchctl", "osascript", "brew", "kill", "killall",
    "reboot", "halt",
]

# Never run, even with confirmation.
DENY = [r"\bformat-volume\b", r"\bdiskpart\b", r"\bbcdedit\b", r"\bcipher\s+/w\b",
        r"\bformat\s+[a-z]:", r"\bclear-disk\b", r"\binitialize-disk\b",
        r"\bmkfs(\.\w+)?\b", r"\bdd\b[^\n]*\bof=/dev/", r"\bdiskutil\s+(erase|partition|zero)",
        r":\(\)\s*\{"]

# Delete-class commands: refused; the model must use the delete_file tool (Recycle Bin).
_DELETE_CMD = re.compile(r"(?<![\w.\-/\\])(?:rm|del|erase|rd|rmdir|ri|remove-item|unlink|shred|"
                         r"clear-content)(?![\w.\-])", re.I)
_INLINE_DELETE = re.compile(r"shutil\.rmtree|os\.(?:remove|unlink|rmdir)|\.unlink\(|\.rmdir\(|"
                            r"File\.Delete|Directory\.Delete", re.I)
DELETE_HINT = ("deleting from the terminal is disabled so deleted files can go to the Recycle "
               "Bin/Trash. Use the delete_file tool instead")

_ABS_WIN = re.compile(r"""(?:(?<![\w])[A-Za-z]:[\\/][^\s"'|;&<>]*)|(?:\\\\[^\s"'|;&<>]+)""")
_ABS_POSIX = re.compile(r"""(?<![\w.:~/])/[^\s"'|;&<>]+""")
_TRAVERSAL = re.compile(r"(?:^|[\s\"'\\/])\.\.(?:[\\/]|$|[\s\"'])")
_HOME_WIN = re.compile(r"(?:^|[\s\"'])~|%(?:userprofile|appdata|homepath|systemroot|windir|temp)%|\$env:", re.I)
_HOME_POSIX = re.compile(r"(?:^|[\s\"'])~|\$\{?HOME\b|\$\{?USER\b")
_GIT = re.compile(r"(?<![\w-])git(?![\w-])", re.I)
_GIT_DANGER = re.compile(r"\bgit\b[^\n;|&]*?(?:\bpush\b|\breset\s+--hard\b|\bclean\b|\brebase\b|"
                         r"\bfilter-branch\b|\bbranch\s+-D\b|--force\b|\s-f\b)", re.I)
_READONLY = re.compile(r"^\s*(?:dir|ls|cat|type|pwd|echo|get-content|get-childitem|git\s+(?:status|log|diff|branch))\b[^;&|<>`$]*$", re.I)
_SETTINGS_FILES = re.compile(r"(?<![\w])(?:permissions\.ya?ml|config\.ya?ml|\.env)(?![\w])", re.I)


@dataclass
class Verdict:
    action: str          # "allow" | "confirm" | "deny"
    reason: str = ""
    human: bool = False  # True: auto-approve may NOT answer this one


class Sandbox:
    def __init__(self, workspace: Path, allowed_dirs: list[Path] | None = None,
                 risky_patterns: list[str] | None = None, confirm_risky: bool = True,
                 permissions: Permissions | None = None, audit: AuditLog | None = None):
        self.workspace = Path(workspace).resolve()
        if permissions is None:
            dirs = dict.fromkeys([self.workspace, *(Path(d).resolve() for d in (allowed_dirs or []))])
            permissions = Permissions(folders=[FolderRule(Path(os.path.realpath(d))) for d in dirs])
        self.perms = permissions
        self.audit = audit
        self.confirm_risky = confirm_risky
        pats = {p.strip().lower() for p in (risky_patterns or []) if p.strip()} | set(DEFAULT_RISKY)
        self._risky = [(p, re.compile(r"(?<![\w-])" + re.escape(p) + r"(?![\w])", re.I))
                       for p in sorted(pats)]
        self._protected_rx = self._build_protected_rx()

    # ---- helpers ------------------------------------------------------------------
    @property
    def allowed(self) -> list[Path]:
        return sorted({f.path for f in self.perms.folders if any(f.level(o) != "off" for o in ("read", "write", "delete"))}
                      | {Path(os.path.realpath(self.workspace))})

    def _build_protected_rx(self):
        names = []
        for p in self.perms.protected:
            s = str(p)
            names += [re.escape(s), re.escape(s.replace("\\", "/"))]
        return re.compile("|".join(names), re.I) if names else None

    def _inside(self, resolved: Path) -> bool:
        r = os.path.normcase(str(resolved))
        for d in self.allowed:
            base = os.path.normcase(str(Path(os.path.realpath(d))))
            if r == base or r.startswith(base.rstrip("\\/") + os.sep):
                return True
        return False

    # ---- files ----------------------------------------------------------------------
    def resolve_path(self, path: str) -> Path:
        """Resolve `path` (relative = inside the workspace, `~` = home) and raise
        PermissionError unless it lands inside a configured, unprotected folder."""
        if not isinstance(path, str) or not path.strip():
            raise PermissionError("empty path")
        p = path.strip().strip('"')
        if "\x00" in p:
            raise PermissionError("null byte in path")
        if IS_WINDOWS:
            if p.startswith(("\\\\", "//")):
                raise PermissionError(f"UNC/device paths are not allowed: {path}")
            if re.match(r"^[A-Za-z]:(?![\\/])", p):
                raise PermissionError(f"drive-relative paths are not allowed: {path}")
            if ":" in re.sub(r"^[A-Za-z]:[\\/]", "", p):
                raise PermissionError(f"alternate data streams are not allowed: {path}")
        if p == "~" or p.startswith(("~/", "~\\")):
            p = os.path.expanduser(p)
        candidate = Path(p)
        if not candidate.is_absolute():
            candidate = self.workspace / candidate
        resolved = Path(os.path.realpath(candidate))  # follows symlinks and junctions
        if self.perms.is_protected(resolved):
            raise PermissionError(f"that path holds Forge's own settings, code or logs; {SETTINGS_ERROR}")
        if not self._inside(resolved):
            raise PermissionError(f"path is outside the allowed directories: {path}")
        return resolved

    def is_path_allowed(self, path: str) -> bool:
        try:
            self.resolve_path(path)
            return True
        except PermissionError:
            return False

    def file_verdict(self, resolved: Path, op: str, state: TurnState | None = None) -> Verdict:
        """Apply the folder's read/write/delete level to an already-resolved path."""
        folder = self.perms.folder_for(resolved)
        if folder is None:
            return Verdict("deny", "path is not in any folder you gave the agent access to")
        level = folder.level(op)
        if level == "off":
            return Verdict("deny", f"{op} access is turned off for {folder.path}")
        tainted_write = bool(state and state.tainted and op != "read")
        if level == "ask":
            return Verdict("confirm", f"{op} in {folder.path} is set to ask", human=tainted_write)
        if tainted_write:
            return Verdict("confirm", f"{op} after reading untrusted web content", human=True)
        return Verdict("allow")

    # ---- terminal --------------------------------------------------------------------
    def check_command(self, command: str, state: TurnState | None = None) -> Verdict:
        if not isinstance(command, str) or not command.strip():
            return Verdict("deny", "empty command")
        for pat in DENY:
            if re.search(pat, command, re.I):
                return Verdict("deny", f"blocked command pattern: {pat}")
        if self.perms.terminal == "off":
            return Verdict("deny", "terminal access is turned off")
        if (self._protected_rx and self._protected_rx.search(command)) or _SETTINGS_FILES.search(command):
            return Verdict("deny", f"the command names Forge's own settings, code or logs; {SETTINGS_ERROR}")
        if _DELETE_CMD.search(command):
            return Verdict("deny", DELETE_HINT)
        if _GIT.search(command):
            if self.perms.git == "off":
                return Verdict("deny", "git access is turned off")
            if _GIT_DANGER.search(command):
                return Verdict("confirm", "git command that publishes or rewrites history")
            if self.perms.git == "ask":
                return Verdict("confirm", "git is set to ask")
        outside = self._outside_reference(command)
        if outside:
            return Verdict("confirm", outside)
        if _INLINE_DELETE.search(command):
            return Verdict("confirm", "inline code that deletes files (bypasses the Recycle Bin)")
        if self.confirm_risky:
            for name, rx in self._risky:
                if rx.search(command):
                    return Verdict("confirm", f"risky command: '{name}'")
        if self.perms.terminal == "ask":
            return Verdict("confirm", "terminal is set to ask")
        if state and state.tainted and not _READONLY.match(command):
            return Verdict("confirm", "command after reading untrusted web content", human=True)
        return Verdict("allow")

    def _outside_reference(self, command: str) -> str:
        rx = _ABS_WIN if IS_WINDOWS else _ABS_POSIX
        for m in rx.findall(command):
            if not self._inside(Path(os.path.realpath(m.rstrip(".,)")))):
                return f"touches a path outside the allowed directories: {m}"
        if _TRAVERSAL.search(command):
            return "uses '..' to leave the working directory"
        if (_HOME_WIN if IS_WINDOWS else _HOME_POSIX).search(command):
            return "references the home/system directory or environment variables"
        return ""

    # ---- deciding --------------------------------------------------------------------
    def authorize(self, verdict: Verdict, confirm: Callable[[str, str], bool] | None,
                  describe: str, state: TurnState | None = None) -> tuple[bool, str, str]:
        """Return (allowed, reason, how). `how` is for the audit log:
        allowed | auto-approved | confirmed | denied | declined | blocked-after-decline |
        no-confirmation-channel."""
        state = state or TurnState()
        if verdict.action == "allow":
            return True, "", "allowed"
        if verdict.action == "deny":
            return False, verdict.reason, "denied"
        if state.declined:
            return False, ("you already declined an action this turn, so nothing that needs approval "
                           "will run. Do not try again or look for another way. Tell the user what "
                           "you wanted to do and why, and let them decide."), "blocked-after-decline"
        if self.perms.auto_approve and not state.tainted and not verdict.human:
            return True, "", "auto-approved"
        if confirm is None:
            return False, (f"needs confirmation ({verdict.reason}) but no confirmation channel "
                           "is available"), "no-confirmation-channel"
        if confirm(describe, verdict.reason):
            return True, "", "confirmed"
        state.declined = True
        return False, (f"user declined ({verdict.reason}). Do NOT retry this or an equivalent "
                       "action (another alias or spelling); tell the user it needs their approval "
                       "and what they could do instead"), "declined"

    def authorize_command(self, command: str, confirm: Callable[[str, str], bool] | None,
                          state: TurnState | None = None) -> tuple[bool, str]:
        state = state or TurnState()
        ok, why, _ = self.authorize(self.check_command(command, state), confirm, command, state)
        return ok, why
