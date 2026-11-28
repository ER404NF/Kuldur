"""Terminal tool: run a shell command in the workspace and stream its output.
PowerShell on Windows; zsh (or bash) on macOS/Linux.

The caller (tools/__init__.py) has already passed the command through the sandbox.
Output is streamed line by line via `emit` (terminal_output events) and returned
to the model, truncated in the middle if long so the context window survives.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Callable

MAX_OUTPUT_CHARS = 6000
IS_WINDOWS = sys.platform == "win32"


def shell_argv(command: str, windows: bool | None = None) -> list[str]:
    windows = IS_WINDOWS if windows is None else windows
    if windows:
        # -NoProfile: the user profile can fail under restricted execution policy
        return ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command]
    shell = "/bin/zsh" if os.path.exists("/bin/zsh") else (shutil.which("bash") or "/bin/sh")
    return [shell, "-c", command]


def _kill_tree(proc: subprocess.Popen) -> None:
    if IS_WINDOWS:
        subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"], capture_output=True)
    else:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            proc.kill()


def _truncate(text: str, limit: int = MAX_OUTPUT_CHARS) -> str:
    if len(text) <= limit:
        return text
    half = limit // 2
    return f"{text[:half]}\n... [{len(text) - limit} chars omitted] ...\n{text[-half:]}"


def run(command: str, cwd: Path, timeout: int = 60,
        emit: Callable[[dict], None] | None = None) -> str:
    proc = subprocess.Popen(
        shell_argv(command),
        cwd=str(cwd), stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, encoding="utf-8", errors="replace",
        start_new_session=not IS_WINDOWS,  # own process group so the whole tree can be killed
    )
    chunks: list[str] = []

    def pump() -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            chunks.append(line)
            if emit:
                emit({"type": "terminal_output", "text": line})

    reader = threading.Thread(target=pump, daemon=True)
    reader.start()
    deadline = time.monotonic() + timeout
    timed_out = False
    while proc.poll() is None:
        if time.monotonic() > deadline:
            timed_out = True
            _kill_tree(proc)  # kill the whole tree; shells spawn children
            break
        time.sleep(0.05)
    proc.wait()
    reader.join(timeout=2)
    out = _truncate("".join(chunks).strip())
    if timed_out:
        return f"[timed out after {timeout}s and was killed]\n{out}"
    return f"[exit code {proc.returncode}]\n{out}" if proc.returncode else (out or "(no output)")
