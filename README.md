# Forge

Forge is a local, self-hosted AI agent for Windows and macOS. It chats, writes and
runs code, manages files through owner-controlled permissions, and records every
attempt in an audit log. The runtime is written in Rust and talks only to the local
Ollama server.

## Current status

- M0: local model selection and benchmarks — complete.
- M1: Rust CLI agent, Ollama streaming, files and terminal — complete.
- M1.5: permissions, audit, tamper protection, decline block and taint — complete.
- M2–M5: UI, web research, Brain and approved skills — not implemented yet.

The selected model is `huihui_ai/qwen3-coder-abliterated:30b`, an 18 GB MoE model
with roughly 3B active parameters. It measured about 7–9 tokens/second on the target
laptop. Large dense models are not practical on its 8 GB VRAM / 16 GB RAM; this MoE
model is the measured exception. `nomic-embed-text` is installed for the future Brain.

## Quickstart

Requirements:

- Rust 1.100 or newer with the MSVC toolchain on Windows.
- Ollama running on `http://localhost:11434`.
- `huihui_ai/qwen3-coder-abliterated:30b` installed in Ollama.

```powershell
# Build and test
cargo test
cargo build --release

# Run one task
.\target\release\forge.exe "Create hello.py and run it"

# Interactive chat
.\target\release\forge.exe

# Inspect effective permissions
.\target\release\forge.exe --permissions

# Auto-approve actions that are normally `ask`
# Hard denials, tainted turns, and prior declines are never overridden.
.\target\release\forge.exe --yes "Delete old.txt"
```

`scripts/run.ps1` is a convenient build-and-run wrapper.

## Permissions

Copy `config/permissions.example.yaml` to `config/permissions.yaml` and edit it
yourself. Without a personal file, safe defaults grant the workspace, Brain vault,
and skills folder read/write access while deletes require confirmation.

The agent cannot modify:

- `config/`, `src/`, `backend/`, `logs/`, `.env`, or `.git/hooks/`
- `Cargo.toml` or `Cargo.lock`
- its loaded permissions, which are fingerprinted and restored if tampered with

Shell deletion commands are denied. `delete_file` moves items to the operating
system Recycle Bin or Trash. The terminal filter is a guard rail, not an isolation
boundary; use a restricted OS account or VM for stronger unattended isolation.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DECISIONS.md](docs/DECISIONS.md),
and [ROADMAP.md](ROADMAP.md).
