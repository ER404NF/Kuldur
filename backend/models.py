"""Ollama client + model registry (STUB - M0/M1).

Two roles: 'agent' (fast 8B, research/tool-use) and 'coder' (14B, heavy coding).
Ollama exposes an OpenAI-compatible API at OLLAMA_HOST.

TODO(M1):
- chat(model, messages, tools=None, stream=True) -> yields tokens / tool calls.
- switch_model(role) helper.
"""

import os

OLLAMA_HOST = os.getenv("OLLAMA_HOST", "http://localhost:11434")

MODELS = {
    "agent": os.getenv("AGENT_MODEL", "huihui_ai/qwen3-abliterated:8b"),
    "coder": os.getenv("CODER_MODEL", "qwen2.5-coder:14b"),
    "embed": os.getenv("EMBED_MODEL", "nomic-embed-text"),
}


def chat(role: str, messages: list, tools: list | None = None, stream: bool = True):
    raise NotImplementedError("Implement in M1. See ROADMAP.md.")
