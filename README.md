# Kuldur

Kuldur is a local, self-hosted AI agent for Windows and macOS. It chats, writes and
runs code, manages files through owner-controlled permissions, and records every
attempt in an audit log. The runtime is written in Rust and talks only to the local
Ollama server.

## Current status

- M0: local model selection and benchmarks — complete.
- M1: Rust CLI agent, Ollama streaming, files and terminal — complete.
- M1.5: permissions, audit, tamper protection, decline block and taint — complete.
- M2: local axum/WebSocket workbench, owner permissions editor and authenticated LAN
  opt-in — complete.
- M3: web research in a visible browser Kuldur controls — implemented.
- Workbench: saved chats, projects, settings, memory meters, interrupt — implemented.
  Dictation needs whisper.cpp installed (see `docs/HANDOFF.md`).
- Live (Windows): with your switch on, Kuldur follows a window or the screen, the
  computer's sound and the microphone, and answers about what is happening. Nothing seen
  or heard is saved, except what you and Kuldur write in the chat.
- M4–M6: Brain, approved skills and packaging — not implemented yet.

The everyday model is `huihui_ai/qwen3-abliterated:8b` (5 GB, about 48 tokens/second on the
target laptop, fully on its 8 GB graphics card). `huihui_ai/qwen3-coder-abliterated:30b`
(18 GB, 7-9 tokens/second) is optional and used for hard coding or when the owner picks
Deep. `qwen3-vl:4b-instruct` is optional and lets Kuldur see. `nomic-embed-text` is for
the future Brain.

## Quickstart

Requirements:

- Rust 1.100 or newer with the MSVC toolchain on Windows.
- Ollama running on `http://localhost:11434`.
- `huihui_ai/qwen3-abliterated:8b` installed in Ollama (Settings, Setup can download it).

```powershell
# Build and test
cargo test
$env:CARGO_BUILD_JOBS = "1" # avoids compiler OOMs on lower-memory Windows machines
cargo build --release

# Run one task
.\target\release\kuldur.exe "Create hello.py and run it"

# Interactive chat
.\target\release\kuldur.exe

# Local browser workbench (http://127.0.0.1:8765)
.\target\release\kuldur.exe --serve

# Inspect effective permissions
.\target\release\kuldur.exe --permissions

# Auto-approve actions that are normally `ask`
# Hard denials, tainted turns, and prior declines are never overridden.
.\target\release\kuldur.exe --yes "Delete old.txt"
```

`scripts/run.ps1` is a convenient build-and-run wrapper.

## Releases and updates

Pushing `main` with a version in `Cargo.toml` that has not been released starts the
release workflow. It tests Kuldur, builds native Windows x64, macOS Apple Silicon,
macOS Intel and Linux x64 binaries, creates installer/portable packages, publishes
SHA-256 checksums and creates the matching GitHub Release. GitHub Pages deploys the
version/download table from `site/`.

Release builds remember their GitHub repository. The workbench checks GitHub Releases
at startup and under **Settings → Updates**. **Update and restart** downloads only the
binary for the current OS/CPU, verifies it against `SHA256SUMS.txt`, replaces the
running executable through a helper process and starts Kuldur with the same arguments.
Local builds can test another channel with `KULDUR_UPDATE_REPOSITORY=owner/repository`.

The macOS workflow creates `.pkg` installers, but public distribution without a
Gatekeeper warning still requires your Apple Developer ID signing/notarization setup.

The web server defaults to loopback and checks browser origins. Kuldur will not listen
on the LAN unless both `--allow-lan` and a 16+ character environment token are provided:

```powershell
$env:KULDUR_AUTH_TOKEN = Read-Host "Kuldur LAN token (16+ characters)" -MaskInput
.\target\release\kuldur.exe --serve --bind 0.0.0.0:8765 --allow-lan
```

Use LAN mode only on a trusted network: the M2 server uses HTTP, not TLS. The token is
submitted once to create an HttpOnly, same-site browser session and is never placed in
the URL or command-line arguments.

## Permissions

Copy `config/permissions.example.yaml` to `config/permissions.yaml` and edit it
yourself, or use **Permissions** in the local workbench. The owner endpoint validates
and hot-reloads the file but is not registered as an agent tool. Without a personal
file, safe defaults grant the workspace, Brain vault, and skills folder read/write
access while deletes require confirmation.

The agent cannot modify:

- `config/`, `src/`, `backend/`, `logs/`, `.env`, or `.git/hooks/`
- `Cargo.toml` or `Cargo.lock`
- its loaded permissions, which are fingerprinted and restored if tampered with

Shell deletion commands are denied. `delete_file` moves items to the operating
system Recycle Bin or Trash. The terminal filter is a guard rail, not an isolation
boundary; use a restricted OS account or VM for stronger unattended isolation.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DECISIONS.md](docs/DECISIONS.md),
and [ROADMAP.md](ROADMAP.md).

## Desktop window, models and memory

- `kuldur --serve --open` (what the installers' shortcuts run) opens Kuldur in its own app window, with no tabs or address bar. Closing the window quits Kuldur. It needs Chrome or Edge; without one it falls back to your default browser. Plain `--serve` only serves the page.
- Settings, Models and memory: pick a Fast, Balanced and Deep model, download suggested or any other Ollama models, and unload the model or close memory-hungry programs (a normal close request, never forced). In Auto mode simple questions go to the Fast model, tool and file jobs to Balanced, and coding to Deep; a missing model falls back to the nearest installed one.
- Research tab: "Open browser window" opens Kuldur's own browser; "Take over browser" pauses the agent while you use it.
