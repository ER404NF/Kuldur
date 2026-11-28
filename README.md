# Forge

A local, self-hosted AI agent that runs entirely on your machine. Chat with it,
watch it work (terminal, code, web research) in real time, and let it build up a
memory ("the Brain") and a library of reusable skills over time.

> Working codename: **Forge**. Rename freely (folder + this file).

## Why this exists
Run a capable, uncensored (abliterated) open model locally with no cloud, no
filtering, and full tool access — a coding + research agent you own.

## Hardware this is tuned for
- ASUS TUF A15 laptop
- AMD Ryzen 7 7435HS (8c/16t)
- 16 GB RAM
- NVIDIA RTX 4060 Laptop, **8 GB VRAM**  <-- the real ceiling
- Windows 11

8 GB VRAM means ~8B models run fast and fully on GPU; ~14B runs with partial CPU
offload (slower). 27B+ is NOT viable locally on this machine.

## Model
| Role | Model | Size | Notes |
|------|-------|------|-------|
| Agent + coder | `huihui_ai/qwen3-coder-abliterated:30b` | ~18 GB | MoE (~3B active), abliterated; ~9 tok/s here, 6/6 on our coding tests |

Served locally by **Ollama** (http://localhost:11434). Benchmarks and the models we
rejected are in `docs/BENCHMARKS.md`.

## What it does
- **Chat** with the agent.
- **Watch it work live**: terminal output, code/diffs, and step-by-step web research.
- **Web research** via OpenCLI (command-line browser) in a sandbox.
- **The Brain**: an Obsidian-format vault (linked markdown notes + graph) it reads
  and writes, with semantic search.
- **Skills**: reusable scripts it saves and reuses (the realistic form of
  "self-improvement" — the model's weights never change).
- **You control what it can touch**: per-folder permissions, deletes go to the Recycle Bin,
  every action is logged, and it cannot change its own settings.
- **No screen control** (mouse/keyboard) by design.

## Status
M0 (models), M1 (CLI agent) and M1.5 (permissions, audit log) are done and tested
(143 tests). Not built yet: the web UI (M2), web research (M3), the Brain (M4), skills (M5).
Try it: `python -m backend.cli "your task"` (see Quickstart).

## Quickstart
```
# 1. Install Ollama models (M0)
ollama pull huihui_ai/qwen3-coder-abliterated:30b
ollama pull nomic-embed-text

# 2. Python env
python -m venv .venv
.venv\Scripts\activate
pip install -r requirements.txt

# 3. Config
copy .env.example .env    # edit model names/paths if needed

# 4. Permissions (optional; safe defaults apply without it)
copy config\permissions.example.yaml config\permissions.yaml    # then edit it yourself

# 5. Run (CLI now; the web UI arrives in M2)
python -m backend.cli "your task"
python -m backend.cli --permissions     # show what the agent may touch
```

## Safety (read this)
This agent runs real commands and reads the web. A malicious web page can try to
inject instructions ("prompt injection"). Mitigations baked into the design:
- Commands run through a **sandbox gate** with confirm-before-risky.
- Web research runs isolated; fetched text is treated as untrusted data.
- The agent only gets the folders you explicitly allow.
See `docs/ARCHITECTURE.md` and `backend/agent/sandbox.py`.

## Develop with Claude Code
Open this folder in Claude Code and work milestone by milestone from `ROADMAP.md`.
