# Architecture

```text
Browser (M2)
    │ HTTP + WebSocket
    ▼
Rust / axum server (M2)
    │
    ├── agent loop            src/agent.rs
    ├── Ollama streaming      src/model.rs
    ├── permission policy     src/permissions.rs
    ├── sandbox gate          src/sandbox.rs
    └── tools                 src/tools/
          ├── files
          └── terminal
    │
    ├── Ollama                localhost:11434
    ├── Brain (M4)            brain/vault/
    └── Skills (M5)           skills/
```

The current entry point is the Rust CLI in `src/main.rs`. M2 will add axum without
changing the agent, sandbox or tool interfaces.

## Events

`src/events.rs` defines the serializable event enum already used by the CLI:

- `chat_token`
- `terminal_output`
- `code_edit`
- `tool_call`
- `tool_result`
- `error`
- `step_limit`
- `done`

M2 adds `confirm_request` and `research_step`. Confirmation requests must carry an
ID, the action, the reason and whether a human is mandatory. Disconnecting the UI
must fail closed.

## Agent flow

1. A new user message creates a fresh `TurnState`.
2. Plain discussion is classified before the model call and receives no tool schemas.
3. Action turns receive the six M1 tool schemas.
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
- Forge settings, Rust source/manifests, former backend path, logs and Git hooks are
  protected even if the project root is listed as an allowed folder.
- Shell deletion is denied. Agent deletion uses the platform Trash API.
- A decline blocks every later action that requires approval during that turn.
- Untrusted content taints the turn; auto-approve cannot authorize its writes or
  non-read-only commands.
- Audit records never contain file bodies or edit text.
- Terminal filtering is a guard rail. Strong isolation requires a restricted OS user
  or VM.

## Current limitations

- The terminal and path design has Windows tests; macOS behavior is not physically
  verified yet.
- The discussion classifier is intentionally small and deterministic.
- The 18 GB model cold-load can take several minutes and leaves very little free RAM.
- Web, memory and skills tools are not registered until their milestones are built.
