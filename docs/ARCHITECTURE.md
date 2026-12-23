# Architecture

```text
Browser
    │ HTTP + WebSocket
    ▼
Rust / axum server          src/server.rs
    │
    ├── agent loop            src/agent.rs
    ├── Ollama streaming      src/model.rs
    ├── permission policy     src/permissions.rs
    ├── sandbox gate          src/sandbox.rs
    └── tools                 src/tools/
          ├── files, edit     read, write, edit, create, move, copy, delete
          ├── search          find_files, search_code
          ├── terminal        run_command
          ├── process, tree   background processes and killing whole process trees
          └── project         check_project (tests or build, short verdict)
    │
    ├── Ollama                localhost:11434
    ├── Brain (M4)            brain/vault/
    └── Skills (M5)           skills/
```

The Rust entry point in `src/main.rs` supports both the CLI and `--serve`. The axum
adapter in `src/server.rs` reuses the same agent, sandbox and tool interfaces. It
serves local static assets, brokers confirmations and keeps one active turn per
WebSocket connection.

The owner-only `/api/permissions` endpoint validates a canonical permissions document,
waits for the agent-turn gate, replaces `config/permissions.yaml`, rebuilds the sandbox
and audits the settings change. The endpoint is intentionally absent from every model
tool schema.

## Events

`src/events.rs` defines the serializable event enum used by both CLI and browser:

- `chat_token`
- `terminal_output`
- `code_edit`
- `tool_call`
- `tool_result`
- `error`
- `step_limit`
- `done`
- `confirm_request`
- `research_step`

Confirmation requests carry an ID, action, reason and whether a human is mandatory.
The server maps replies back to the synchronous sandbox gate. A decline, cancellation
or UI disconnect fails closed.

## Agent flow

1. A new user message creates a fresh `TurnState`.
2. Plain discussion is classified before the model call and receives no tool schemas.
3. Action turns receive the tool schemas from `tools::tool_schemas`.
4. Ollama streams tokens and returns native or recovered known tool calls.
5. Every tool call enters the single dispatcher.
6. The dispatcher verifies the permissions fingerprint, asks the sandbox for a
   verdict, authorizes it, runs the tool, and writes the audit record.
7. The result is returned to the model until it answers, is cancelled, repeats a call,
   or reaches the step limit.

## Safety invariants

- Paths resolve through existing ancestors so symlinks and Windows junctions are
  followed before authorization.
- Containment checks require equality or a separator boundary; `workspace2` cannot
  match `workspace`.
- Kuldur settings, Rust source/manifests, former backend path, logs and Git hooks are
  protected even if the project root is listed as an allowed folder.
- Shell deletion is denied. Agent deletion uses the platform Trash API.
- Commit messages are not scanned as commands, and names such as `Cargo.toml` or
  `app/src/` are allowed only when a plain command clearly points at an unprotected
  file in an allowed folder. Anything the parser cannot follow gets the strict rules.
- Background processes pass the same gate as `run_command`. Kuldur owns their whole
  tree: a Windows job object, or a Unix process group with a watchdog, ends it when
  Kuldur ends, also after a crash.
- Moving a file to a folder with other permissions counts as a deletion at the source.
- A decline blocks every later action that requires approval during that turn.
- Untrusted content taints the turn; auto-approve cannot authorize its writes or
  non-read-only commands.
- Audit records never contain file bodies or edit text.
- Permission saves cannot race an active turn; new turns clone the newly validated
  sandbox only after the owner update completes.
- Non-loopback serving requires `--allow-lan` plus `KULDUR_AUTH_TOKEN`. Successful login
  creates an HttpOnly, same-site session cookie, and WebSocket upgrades require it.
- Browser origins must match the configured local origin or the request's own Host.
- Terminal filtering is a guard rail. Strong isolation requires a restricted OS user
  or VM.

## Current limitations

- The terminal and path design has Windows tests; macOS behavior is not physically
  verified yet.
- The discussion classifier is intentionally small and deterministic.
- The 18 GB model cold-load can take several minutes and leaves very little free RAM.
- Browser cancellation is cooperative and takes effect at the next model stream or
  confirmation boundary.
- LAN mode is authenticated but remains plain HTTP; use it only on a trusted network.
- Web, memory and skills tools are not registered until their milestones are built.
