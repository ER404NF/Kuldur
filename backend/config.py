"""Config loading. Reads config/config.yaml (falls back to config.example.yaml),
then lets environment variables override the most common settings."""

from __future__ import annotations

import os
from dataclasses import dataclass, field
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent


@dataclass
class Config:
    agent_model: str
    coder_model: str
    embed_model: str
    ollama_host: str
    max_context_tokens: int
    brain_vault: Path
    skills_dir: Path
    workspace_dir: Path
    allowed_dirs: list[Path]
    confirm_risky: bool
    risky_patterns: list[str] = field(default_factory=list)
    max_steps: int = 15
    command_timeout: int = 60


def _p(value: str) -> Path:
    path = Path(value)
    return (path if path.is_absolute() else ROOT / path).resolve()


def load_config(path: Path | None = None) -> Config:
    if path is None:
        path = ROOT / "config" / "config.yaml"
        if not path.exists():
            path = ROOT / "config" / "config.example.yaml"
    raw = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
    models, ollama = raw.get("models", {}), raw.get("ollama", {})
    paths, safety = raw.get("paths", {}), raw.get("safety", {})
    env = os.environ.get

    workspace = _p(env("WORKSPACE_DIR", paths.get("workspace_dir", "./workspace")))
    return Config(
        agent_model=env("AGENT_MODEL", models.get("agent", "")),
        coder_model=env("CODER_MODEL", models.get("coder", "")),
        embed_model=env("EMBED_MODEL", models.get("embed", "nomic-embed-text")),
        ollama_host=env("OLLAMA_HOST", ollama.get("host", "http://localhost:11434")),
        max_context_tokens=int(env("MAX_CONTEXT_TOKENS", ollama.get("max_context_tokens", 8192))),
        brain_vault=_p(env("BRAIN_VAULT", paths.get("brain_vault", "./brain/vault"))),
        skills_dir=_p(env("SKILLS_DIR", paths.get("skills_dir", "./skills"))),
        workspace_dir=workspace,
        allowed_dirs=[_p(d) for d in safety.get("allowed_dirs", [str(workspace)])],
        confirm_risky=str(env("CONFIRM_RISKY_COMMANDS", safety.get("confirm_risky_commands", True))).lower()
        in ("1", "true", "yes"),
        risky_patterns=list(safety.get("risky_patterns", [])),
        max_steps=int(raw.get("agent", {}).get("max_steps", 15)),
        command_timeout=int(raw.get("agent", {}).get("command_timeout", 60)),
    )
