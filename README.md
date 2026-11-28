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

## Models (two-model setup)
| Role | Model (verify exact tag at M0) | Approx size | Notes |
|------|-------------------------------|-------------|-------|
| Research / agent | `huihui_ai/qwen3-abliterated:8b` | ~5 GB Q4 | Fast, strong tool-calling |
| Heavy coding | `qwen2.5-coder:14b` (or abliterated variant) | ~9 GB Q4 | Smarter on code, slower |

Served locally by **Ollama** (OpenAI-compatible API at http://localhost:11434).

## What it does
- **Chat** with the agent.
- **Watch it work live**: terminal output, code/diffs, and step-by-step web research.
- **Web research** via OpenCLI (command-line browser) in a sandbox.
- **The Brain**: an Obsidian-format vault (linked markdown notes + graph) it reads
  and writes, with semantic search.
- **Skills**: reusable scripts it saves and reuses (the realistic form of
  "self-improvement" — the model's weights never change).
- **No desktop control** (by design).

## Status
Scaffold only. See `ROADMAP.md` for milestones. Nothing is implemented yet;
files under `backend/`, `frontend/`, and `brain/` are stubs with TODOs.

## Quickstart (once implemented)
```
# 1. Install Ollama models (M0)
ollama pull huihui_ai/qwen3-abliterated:8b
ollama pull qwen2.5-coder:14b

# 2. Python env
python -m venv .venv
.venv\Scripts\activate
pip install -r requirements.txt

# 3. Config
copy .env.example .env    # edit model names/paths if needed

# 4. Run (M2+)
python -m backend.main
# then open frontend/index.html (or the served URL)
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
