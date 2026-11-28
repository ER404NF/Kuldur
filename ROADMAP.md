# Forge — Roadmap

Decisions (see `docs/DECISIONS.md`): one model (abliterated Qwen3-Coder 30B), step-by-step
research view, custom app, no screen control, user-owned permissions, audited.

Legend: [ ] todo  [~] in progress  [x] done

## M0 — Foundation
- [x] Verify exact Ollama tags for the two models (search ollama.com / HF).
- [x] `ollama pull` both models.
- [x] Benchmark tokens/sec on the 4060 for each (note in `docs/BENCHMARKS.md`).
- [x] Confirm tool-calling works: agent 8B 5/5 native; coder 14B 0/5 structured
      (emits correct JSON in `content`; M1 loop parses it as a fallback).
- [x] Decide context length per model: agent 8k, coder 4k (see `docs/BENCHMARKS.md`).
Deliverable: two working local models you can chat with.

## M1 — Agent core (CLI, no UI)
- [x] Ollama client wrapper (`backend/models.py`); single model now, `role` arg kept for switching later.
- [x] Agent loop (`backend/agent/loop.py`): reason -> tool call -> observe -> repeat.
- [x] Tools: terminal (`tools/terminal.py`), file read/write/edit (`tools/files.py`).
- [x] Sandbox gate (`backend/agent/sandbox.py`): allowlist dirs, confirm risky cmds.
- [x] Run a real task end-to-end from the terminal (`python -m backend.cli "..."`; logs in `scripts/m1_e2e_*.log`).
Deliverable: a working tool-using agent you can drive from a prompt.

## M1.5 — Permissions, audit, safety (done)
- [x] `config/permissions.yaml`: per-folder read/write/delete + terminal/git/web/downloads
      levels (off|ask|allow) and `auto_approve` (`config/permissions.example.yaml`).
- [x] Agent cannot change settings: protected paths, settings-tool refusal, tamper
      detection with restore, terminal commands naming settings/code/logs denied.
- [x] Decline block: after a "no", nothing that needs approval runs for the rest of the turn.
- [x] Taint: after untrusted web content, writes/deletes/commands need a human yes.
- [x] `delete_file` -> Recycle Bin/Trash; shell deletes denied.
- [x] Audit log `logs/audit-*.jsonl` of every action incl. refused ones.
- [x] Cross-platform terminal/sandbox logic (macOS unverified on a real Mac).
- [x] "Discuss vs act" rule in the system prompt (partly effective; see M2 follow-ups).
Follow-ups: model still sometimes runs needless tools in pure discussion; M2 adds the
settings panel and approve buttons; M3 enforces `web`/`downloads` and wires taint.

## M2 — UI + live work views
- [ ] FastAPI + WebSocket server (`backend/main.py`).
- [ ] Frontend shell (`frontend/`): chat pane + side panel with tabs.
- [ ] Live terminal panel (stream stdout/stderr; xterm.js).
- [ ] Live code panel (show file writes/diffs; Monaco).
- [ ] Event protocol backend<->frontend (see `docs/ARCHITECTURE.md`).
Deliverable: chat with the agent and watch terminal + code live.

## M3 — Web research
- [ ] OpenCLI wrapper (`tools/web_research.py`): search, open, read pages.
- [ ] Research panel: show each page opened + extracted text, step by step.
- [ ] Injection safety: wrap fetched content as untrusted; never auto-exec from it.
Deliverable: the agent researches on the web and you watch it, safely.

## M4 — The Brain (memory)
- [ ] Obsidian vault layout under `brain/vault/` (already seeded).
- [ ] Memory tool (`tools/memory.py`): write notes w/ [[wikilinks]], read, search.
- [ ] Semantic index (embeddings via Ollama `nomic-embed-text` or similar + a
      local vector store) for fast recall.
- [ ] Auto-write: after a session, agent saves findings + links them in.
- [ ] Graph is viewable in Obsidian (point Obsidian at `brain/vault`).
Deliverable: the agent remembers and retrieves across sessions.

## M5 — Skills / self-improvement
- [ ] Skills store under `skills/`: reusable scripts + a short recipe each.
- [ ] Retrieval: before new work, agent checks for an existing skill.
- [ ] Capture: after solving something reusable, agent saves a skill.
Deliverable: the agent reuses past solutions instead of redoing them.

## M6 — Polish
- [ ] One-command start (`scripts/run.ps1`).
- [ ] Model switcher in the UI.
- [ ] Config UI for safety + paths.
- [ ] Packaging / autostart (optional).
