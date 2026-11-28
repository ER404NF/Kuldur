"""Command-line driver for the agent (M1; the web UI arrives in M2).

  python -m backend.cli                 interactive chat
  python -m backend.cli "make a ..."    run one task and exit
  python -m backend.cli --permissions   show the effective permissions and exit
  python -m backend.cli --yes "..."     auto-approve for this session only (see config/permissions.example.yaml)
"""

from __future__ import annotations

import argparse
import sys
import threading

from .agent.factory import build_sandbox
from .agent.loop import run_agent
from .config import load_config
from .models import Ollama

DIM, RESET, YELLOW, RED = "\033[2m", "\033[0m", "\033[33m", "\033[31m"


def make_emit():
    state = {"in_text": False}

    def emit(ev: dict) -> None:
        t = ev["type"]
        if t == "chat_token":
            state["in_text"] = True
            print(ev["text"], end="", flush=True)
            return
        if state["in_text"]:
            print()
            state["in_text"] = False
        if t == "tool_call":
            args = ", ".join(f"{k}={str(v)[:80]!r}" for k, v in ev["arguments"].items())
            print(f"{YELLOW}> {ev['name']}({args}){RESET}")
        elif t == "terminal_output":
            print(f"{DIM}  | {ev['text'].rstrip()}{RESET}")
        elif t == "code_edit":
            print(f"{DIM}{ev['diff'].rstrip()}{RESET}")
        elif t == "tool_result" and ev["name"] != "run_command":
            first = ev["text"].strip().splitlines()[:1]
            color = RED if ev["text"].startswith("ERROR") else DIM
            print(f"{color}  = {first[0][:160] if first else ''}{RESET}")
        elif t == "error":
            print(f"{RED}error: {ev['message']}{RESET}")
        elif t == "step_limit":
            print(f"{RED}step limit reached{RESET}")

    return emit


def make_confirm():
    def confirm(command: str, reason: str) -> bool:
        print(f"{YELLOW}! needs your approval: {reason}\n  {command}{RESET}")
        try:
            return input("  allow? [y/N] ").strip().lower() in ("y", "yes")
        except EOFError:  # no terminal attached: fail closed
            return False

    return confirm


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser(prog="forge")
    ap.add_argument("task", nargs="*", help="task to run; omit for interactive chat")
    ap.add_argument("--yes", action="store_true", help="auto-approve for this session (still asks after web content or a decline)")
    ap.add_argument("--permissions", action="store_true", help="print effective permissions and exit")
    ap.add_argument("--role", default="agent", choices=["agent", "coder"])
    args = ap.parse_args()

    config = load_config()
    config.workspace_dir.mkdir(parents=True, exist_ok=True)
    sandbox = build_sandbox(config)
    if args.yes:
        sandbox.perms.auto_approve = True  # in memory only; the settings file is untouched
    if args.permissions:
        print(sandbox.perms.summary())
        return 0
    client = Ollama(config)
    emit, confirm = make_emit(), make_confirm()
    history: list[dict] = []

    def turn(text: str) -> None:
        cancel = threading.Event()
        try:
            run_agent(text, emit, config=config, sandbox=sandbox, client=client,
                      history=history, confirm=confirm, cancel=cancel, role=args.role)
        except KeyboardInterrupt:
            cancel.set()
            print(f"\n{RED}interrupted{RESET}")

    print(f"{DIM}model: {client.model_for(args.role)}  workspace: {config.workspace_dir}")
    print(f"auto-approve: {'ON' if sandbox.perms.auto_approve else 'off'}  "
          f"audit log: logs/audit-*.jsonl{RESET}")
    if args.task:
        turn(" ".join(args.task))
        return 0
    print("Interactive mode. Empty line or Ctrl-D to quit.")
    while True:
        try:
            text = input("\nyou> ").strip()
        except (EOFError, KeyboardInterrupt):
            return 0
        if not text:
            return 0
        turn(text)


if __name__ == "__main__":
    raise SystemExit(main())
