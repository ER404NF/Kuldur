"""Builds the Sandbox with the user's permissions and the audit log."""

from __future__ import annotations

from pathlib import Path

from ..config import ROOT, Config
from .permissions import AuditLog, Permissions
from .sandbox import Sandbox

PERMISSIONS_FILE = ROOT / "config" / "permissions.yaml"
LOG_DIR = ROOT / "logs"


def build_sandbox(config: Config, permissions_file: Path | None = None,
                  log_dir: Path | None = None) -> Sandbox:
    perms = Permissions.load(permissions_file or PERMISSIONS_FILE, ROOT,
                             config.workspace_dir, config.allowed_dirs)
    return Sandbox(config.workspace_dir, config.allowed_dirs, config.risky_patterns,
                   config.confirm_risky, perms, AuditLog(log_dir or LOG_DIR))
