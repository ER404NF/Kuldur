"""Ollama client.

One local model serves every role now (the abliterated 30B coder), but the role
argument is kept so a second model can be added back without touching callers.

chat() streams events:
  {"type": "token", "text": str}               assistant text as it arrives
  {"type": "tool_calls", "calls": [ToolCall]}  structured tool calls
  {"type": "done", "stats": {...}}             timing / token counts
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass
from typing import Iterator

import httpx

from .config import Config


@dataclass
class ToolCall:
    name: str
    arguments: dict


class ModelError(RuntimeError):
    pass


class Ollama:
    def __init__(self, config: Config):
        self.config = config
        self.client = httpx.Client(
            base_url=config.ollama_host,
            # long read timeout: the first token can take minutes on a cold 19 GB load
            timeout=httpx.Timeout(connect=10, read=600, write=30, pool=10),
        )

    def model_for(self, role: str) -> str:
        return self.config.coder_model if role == "coder" else self.config.agent_model

    def chat(self, messages: list[dict], tools: list[dict] | None = None,
             role: str = "agent", temperature: float = 0.2,
             num_predict: int = 2048) -> Iterator[dict]:
        body = {
            "model": self.model_for(role),
            "messages": messages,
            "stream": True,
            "options": {"num_ctx": self.config.max_context_tokens,
                        "temperature": temperature, "num_predict": num_predict},
        }
        if tools:
            body["tools"] = tools
        text_parts: list[str] = []
        calls: list[ToolCall] = []
        stats: dict = {}
        try:
            with self.client.stream("POST", "/api/chat", json=body) as resp:
                if resp.status_code != 200:
                    raise ModelError(f"Ollama {resp.status_code}: {resp.read().decode()[:300]}")
                for line in resp.iter_lines():
                    if not line:
                        continue
                    chunk = json.loads(line)
                    if "error" in chunk:
                        raise ModelError(chunk["error"])
                    msg = chunk.get("message", {})
                    if msg.get("content"):
                        text_parts.append(msg["content"])
                        yield {"type": "token", "text": msg["content"]}
                    for tc in msg.get("tool_calls") or []:
                        fn = tc.get("function", {})
                        args = fn.get("arguments") or {}
                        if isinstance(args, str):
                            args = _loads_lenient(args)
                        calls.append(ToolCall(fn.get("name", ""), args))
                    if chunk.get("done"):
                        stats = {k: chunk.get(k) for k in
                                 ("eval_count", "eval_duration", "prompt_eval_count", "total_duration")}
        except httpx.ConnectError as e:
            raise ModelError(f"Cannot reach Ollama at {self.config.ollama_host}. Is it running?") from e
        except httpx.ReadTimeout as e:
            raise ModelError("Ollama timed out waiting for the model.") from e

        # Some models put the call in the text as JSON instead of the tool_calls field.
        if not calls and tools:
            calls = parse_text_tool_calls("".join(text_parts), {t["function"]["name"] for t in tools})
        if calls:
            yield {"type": "tool_calls", "calls": calls}
        yield {"type": "done", "stats": stats}


def _loads_lenient(s: str) -> dict:
    try:
        v = json.loads(s)
        return v if isinstance(v, dict) else {}
    except json.JSONDecodeError:
        return {}


_FENCE = re.compile(r"```(?:json)?\s*(.*?)```", re.S)
_TAG = re.compile(r"<tool_call>\s*(.*?)\s*</tool_call>", re.S)


def parse_text_tool_calls(text: str, known: set[str]) -> list[ToolCall]:
    """Recover tool calls the model wrote as text, e.g.
    {"name": "run_command", "arguments": {...}} bare, fenced, or in <tool_call> tags.
    Only names in `known` are accepted, so ordinary JSON in an answer is not run."""
    candidates = _TAG.findall(text) + _FENCE.findall(text) + [text.strip()]
    for cand in candidates:
        cand = cand.strip()
        if not cand.startswith(("{", "[")):
            continue
        try:
            data = json.loads(cand)
        except json.JSONDecodeError:
            continue
        items = data if isinstance(data, list) else [data]
        calls = []
        for it in items:
            if isinstance(it, dict) and it.get("name") in known:
                args = it.get("arguments", it.get("parameters", {}))
                if isinstance(args, str):
                    args = _loads_lenient(args)
                if isinstance(args, dict):
                    calls.append(ToolCall(it["name"], args))
        if calls:
            return calls
    return []
