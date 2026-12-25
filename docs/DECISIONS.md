# Decisions

Originally locked 2026-11-28; revised after the M0 benchmarks and the M1.5 design.

1. **One model**: `huihui_ai/qwen3-coder-abliterated:30b` (MoE, ~3B active) is both
   agent and coder. Chosen because it passed 6/6 coding tasks (8B: 3/6, 14B: 4/6) and
   is abliterated. Cost: ~9 tok/s on this laptop. The 8B, 14B and 7B were removed
   (`ollama pull huihui_ai/qwen3-abliterated:8b` brings the 8B back). See `docs/BENCHMARKS.md`.
   *Revised 2026-12-23*: the 8B (`huihui_ai/qwen3-abliterated:8b`, ~48 tok/s) is the
   main model and Setup asks for it first. The 30B is optional, for hard coding.
2. **Research view**: step-by-step (each page opened + text read) via OpenCLI.
   Not a literal "watch the browser scroll" view.
3. **Build**: custom backend + custom UI (not wrapping an existing agent).
4. **Desktop control, off by default** (revised 2026-12-23 at the owner's request; it
   was "no screen control" because a vision model did not fit in memory). Kuldur reads
   windows as numbered controls through Windows UI Automation, which needs no vision
   model; pictures are only a fallback. The owner turns it on in Permissions. With
   "ask", a person approves each program once per job. Kuldur's own window, terminals,
   password managers, security and system settings and password fields are refused, and
   browsers are read-only. macOS added 2026-12-25 with the same rules through its
   Accessibility API; macOS itself also asks the owner for two permissions.
5. **Permissions are user-owned** (`config/permissions.yaml`): per folder read/write/delete
   and per area (terminal, git, web, downloads, desktop) = off | ask | allow, plus an optional
   `auto_approve`. The agent cannot change them; its own settings, code and logs are
   protected paths, and tampering is detected, undone and logged.
6. **Auto-approve has limits**: never overrides hard denials, never applies after the
   agent read untrusted web content in the same turn, never after the user said no.
7. **Deletes go to the Recycle Bin / Trash** (`delete_file` tool). Shell delete
   commands are blocked.
8. **Every action is logged** to `logs/audit-*.jsonl` (file contents are not logged).
9. **Cross-platform**: Windows now; macOS paths written but untested (a Mac mini M4
   with 32 GB could run the same 30B model in fast memory).
10. **Two chat models** (2026-12-23, revises decision 1): the 8B is the default because
    speed matters for everyday work; the 30B is optional, for hard coding.
11. **Live seeing and hearing, only while the owner has it on** (2026-12-23 at the
    owner's request; revises "no spoken replies and no always-on listening" from M3).
    Only the interface can start it, there is no tool for it, and it ends with its
    window. Sound, pictures and the timeline stay in memory. Recognition runs on the
    processor with whisper.cpp, so the graphics card stays free for the chat model.
    Hands-free speech is the owner's word for a message, never for an approval.

## Hard constraint
8 GB VRAM + 16 GB RAM. The 30B runs ~60-70% on CPU and leaves almost no free RAM.
"Self-improvement" = growing memory + skills, not changing weights.
The terminal sandbox is a guard rail, not a security boundary: for real isolation,
run Kuldur under a restricted OS user or a VM.
