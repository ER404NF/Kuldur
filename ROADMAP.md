# Kuldur — Roadmap

Legend: `[ ]` todo, `[~]` in progress, `[x]` done.

## M0 — Foundation

- [x] Benchmark candidate local models and tool calling.
- [x] Select `huihui_ai/qwen3-coder-abliterated:30b` as the sole chat/coding model.
- [x] Set the context window to 8192 and keep thinking mode disabled.
- [x] Retain `nomic-embed-text` for M4.

Deliverable: a measured local model served by Ollama. Results are in
`docs/BENCHMARKS.md`.

## M1 — Rust agent core

- [x] Ollama `/api/chat` NDJSON streaming client with a 600-second cold-load timeout.
- [x] Native structured tool calls plus known-tool-only text JSON recovery.
- [x] Agent loop: model → tool → observation, repeat guard, step limit and cancellation.
- [x] Context trimming that retains the system prompt and latest user message.
- [x] File read/write/edit/list/delete tools with diff events.
- [x] Streamed PowerShell or POSIX shell with whole-process-tree timeout termination.
- [x] Rust CLI: task, interactive, `--permissions`, `--yes`, and role compatibility.
- [x] Discussion pre-classification: plainly conversational turns receive no tool schemas.

Deliverable: `kuldur.exe`, a local tool-using CLI agent.

## M1.5 — Permissions, audit and safety

- [x] Per-folder read/write/delete and terminal/git/web/download levels.
- [x] Protected Rust source, manifests, settings, logs and Git hooks.
- [x] Junction/symlink resolution before folder authorization.
- [x] UNC, device, drive-relative and alternate-data-stream rejection on Windows.
- [x] Permissions fingerprint, restoration and refusal after tampering.
- [x] Decline block for all later approval-requiring actions in the same turn.
- [x] Taint: writes and non-read-only commands require a human after untrusted content.
- [x] Recycle Bin/Trash deletion; terminal deletes remain denied.
- [x] Append-only audit JSONL with content lengths/hashes rather than contents.
- [x] Rust parity matrix, Clippy with warnings denied, and live A/B/C safety checks.

The former Python runtime was retained until parity and has now been removed. M1 and
M1.5 are Rust-only.

## M2 — UI and live work views

- [x] Add an axum server bound to `127.0.0.1`.
- [x] Add a typed WebSocket event protocol and cooperative cancellation.
- [x] Build the chat pane and terminal/code/research tabs from `frontend/`.
- [x] Render streamed terminal output and file diffs.
- [x] Add approval dialogs with request IDs, reasons and `human_required`.
- [x] Add a user-only permissions editor outside the agent tool surface.
- [x] Keep all frontend assets local; do not require a CDN.
- [x] Restrict browser origins and require explicit opt-in plus token login before LAN
      exposure.

Deliverable: chat with Kuldur and watch its work live.

## M3 — Web research

Decisions (2026-12-06): Kuldur drives its own visible Chrome/Edge window over the
DevTools protocol (no OpenCLI). It uses a separate profile with none of the owner's
logins. The owner can take over at any time. Kuldur runs one job at a time (the 30B
model uses nearly all RAM); there are no background jobs.
"No spoken replies and no always-on listening" was part of this and was revised on
2026-12-23 at the owner's request: see "Live" below. Nothing listens or watches unless
the owner has switched it on.

- [x] Launch a dedicated browser window with its own profile; tools to open/close tabs,
      navigate, read page text, click and type (screenshots not yet implemented).
- [x] "Take over" button: pauses the agent, and the agent re-reads the page on resume.
- [x] Enforce web permission (off/ask/allow); downloads are always denied in M3.
- [x] Emit every search/open/read/click operation as a `research_step`.
- [x] Mark fetched content untrusted before it reaches the model context; any form
      submit, login or download waits for the owner.
- [x] Test hostile pages that request commands, writes or permission changes.
- [ ] Save findings: works today through write_file into allowed folders; a dedicated note tool comes with M4.
- [~] Voice dictation: record in the workbench, transcribe locally (Whisper) into the
      message box for review; audio never leaves the machine. whisper.cpp and
      the base model are installed; recording from a real microphone still needs a test.

Deliverable: safe, step-by-step local web research, with dictation.

## Workbench redesign (2026-12-13)

- [x] Sidebar with projects and saved chats; project instructions.
- [x] Send and interrupt button, approval cards, activity panel, light/dark theme.
- [x] Settings: permissions, memory/disk usage, model and voice.
- [x] llama.cpp backend for hosting the model on another machine.
- [ ] Owner walkthrough with the live model.

## Live: seeing and hearing (2026-12-23)

- [x] Captions of the computer's sound and the microphone, a second or so behind.
- [x] Follow one window or the main screen: text first, the vision model only when text
      says too little.
- [x] A short timeline in memory that goes along with messages; nothing on disk.
- [x] Hands-free messages, and replies read aloud by a voice on this computer (off by default).
- [x] Only the owner starts it; a bar with Stop shows while anything is on.
- [ ] Try it with a live chat and vision model, and with a real microphone.
- [ ] macOS and Linux (they say "not available yet").
- [ ] Choose a second monitor; hands-free with headphones while something plays.

## M4 — Brain

- [ ] Markdown note CRUD and `[[wikilinks]]` under `brain/vault/`.
- [ ] Exact search and lightweight metadata index.
- [ ] Incremental embeddings through local `nomic-embed-text` after memory benchmarking.
- [ ] Reviewable, audited session summaries.

Deliverable: durable local recall without a heavy vector service.

## M5 — Skills

- [ ] Save generated recipes/scripts to `skills/drafts/` only.
- [ ] Require explicit owner promotion into a hashed `skills/approved/` store.
- [ ] Run approved skills through the normal sandbox and terminal authorization.

Deliverable: reusable solutions without allowing self-approved executable capabilities.

## M6 — Packaging and hardening

- [ ] One-command UI startup and graceful shutdown.
- [ ] Release packaging and optional autostart.
- [ ] Crash recovery and log rotation.
- [ ] Validate POSIX behavior on a real Mac mini.
- [ ] Add model switching only if a second model is installed and benchmarked.
