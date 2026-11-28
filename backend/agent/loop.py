"""The agent loop (STUB - M1).

Core cycle: build prompt -> model emits tool call -> sandbox-gate it -> run tool
-> feed observation back -> repeat until the model produces a final answer.

TODO(M1):
- Define the tool schema list (terminal, files, web_research, memory).
- Parse tool calls from the model output (Qwen native tool-calling).
- Emit events for the UI at each step (M2).
"""

from typing import Callable


def run_agent(user_message: str, emit: Callable[[dict], None], role: str = "agent"):
    raise NotImplementedError("Implement in M1. See ROADMAP.md.")
