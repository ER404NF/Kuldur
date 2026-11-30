# Forge handoff

Current as of 2026-12-01. M1 and M1.5 are now fully Rust; the former Python runtime
was removed only after unit, static and live parity checks.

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
- `src/main.rs`: CLI.

The HTML/CSS/JS frontend remains an M2 stub. Web, memory and skills are not yet tool
schemas, so the model cannot invoke them.

## Verified baseline

Run:

```powershell
cargo test -- --test-threads=1
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
.\target\release\forge.exe --permissions
```

The Rust suite covers the old parameterized Python scenarios through unit tests and
`tests/rust_parity.rs`. The last Python reference run passed all 143 tests immediately
before the Python source was removed.

Live checks completed on Windows:

1. Discussion prompt answered with no tool audit and no workspace mutation.
2. Delete with closed stdin asked once, declined, preserved the file and did not try
   another command.
3. Delete with `--yes` removed the file from the workspace. Windows Shell confirmed
   the item in the real Recycle Bin with original location `D:\Kuldur\workspace`.

## Safety rules that must not regress

1. Resolve symlinks/junctions before folder and protected-path checks.
2. Never let the model modify settings, `src/`, manifests, logs or Git hooks.
3. Hard deny shell deletion and destructive disk commands.
4. Apply decline block before auto-approve.
5. Require a human after untrusted content even when auto-approve is enabled.
6. Audit every attempted tool call without file contents.
7. Fail closed when no confirmation channel exists.

## Working tree

The Rust cutover is intentionally uncommitted. Do not commit unless the owner asks.
`.serena/`, `target/`, logs, personal permissions and workspace scratch content are
ignored. Inspect `git status` before any future commit.

## Next milestone

M2: add axum and WebSocket support around the existing typed events. Keep the frontend
as ordinary HTML/CSS/JavaScript; do not build a WASM UI. Bind to `127.0.0.1`, fail
closed on UI disconnect, and add authentication before LAN exposure.

See `ROADMAP.md` and `docs/ARCHITECTURE.md` for the remaining milestones.
