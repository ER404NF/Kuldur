# Forge handoff

Current as of 2026-12-01. M1 and M1.5 are fully Rust and committed at `9c56ba9`.
M2 is implemented and awaiting its own commit.

## What exists

- `src/config.rs`: YAML configuration plus environment overrides.
- `src/permissions.rs`: folder/area permissions, audit log, turn state and tamper restore.
- `src/sandbox.rs`: path and command policy plus confirmation precedence.
- `src/tools/files.rs`: read/write/edit/list and Trash deletion.
- `src/tools/terminal.rs`: streamed shell execution and process-tree timeout kill.
- `src/tools/mod.rs`: tool schemas, audited dispatcher and settings-tool refusal.
- `src/model.rs`: Ollama NDJSON streaming and safe text tool-call recovery.
- `src/agent.rs`: discussion/action routing, context trimming and guarded loop.
- `src/events.rs`: typed serializable runtime events.
- `src/server.rs`: loopback-only axum server, WebSocket session and confirmation broker.
- `src/main.rs`: CLI and `--serve` entry point.
- `frontend/`: dependency-free chat workbench with terminal, code and research views.

The workbench streams chat, terminal output and code diffs, supports cancellation,
displays fail-closed approval dialogs and hot-reloads owner-edited permissions. LAN
mode requires explicit opt-in and token login. Web, memory and skills are not yet tool
schemas, so the research view is intentionally empty until M3.

## Verified baseline

Run:

```powershell
cargo test -- --test-threads=1
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
.\target\release\forge.exe --permissions
```

The Rust suite currently passes 37 unit tests and 10 parity tests. It covers the old
parameterized Python scenarios through unit tests and `tests/rust_parity.rs`. The last
Python reference run passed all 143 tests immediately before the Python source was
removed.

Live checks completed on Windows:

1. Discussion prompt answered with no tool audit and no workspace mutation.
2. Delete with closed stdin asked once, declined, preserved the file and did not try
   another command.
3. Delete with `--yes` removed the file from the workspace. Windows Shell confirmed
   the item in the real Recycle Bin with original location `D:\Kuldur\workspace`.
4. The browser connected over WebSocket, streamed an exact model response, surfaced
   a delete approval request and preserved the file when declined.
5. The browser permissions editor loaded the three effective default folder rules,
   rendered responsively and added/removed a draft rule without mutating the real file.

## Safety rules that must not regress

1. Resolve symlinks/junctions before folder and protected-path checks.
2. Never let the model modify settings, `src/`, manifests, logs or Git hooks.
3. Hard deny shell deletion and destructive disk commands.
4. Apply decline block before auto-approve.
5. Require a human after untrusted content even when auto-approve is enabled.
6. Audit every attempted tool call without file contents.
7. Fail closed when no confirmation channel exists.

## Working tree

The verified Rust cutover is committed at `9c56ba9`. The completed M2 implementation
is currently uncommitted. `.serena/`, `target/`, logs, personal permissions and
workspace scratch content are ignored. Inspect `git status` before any future commit.

## Next milestone

M3: add safe web research through OpenCLI using argument arrays. Enforce web and
download permissions separately, emit `research_step` for every operation, taint all
fetched content and test hostile-page prompt injection. Keep the current ordinary
HTML/CSS/JavaScript frontend; do not add a WASM UI.

See `ROADMAP.md` and `docs/ARCHITECTURE.md` for the remaining milestones.
