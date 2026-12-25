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
          ├── project         check_project (tests or build, short verdict)
          └── desktop         desktop_look, desktop_act (only offered when allowed)
    │
    ├── desktop control       src/desktop.rs (rules), src/desktop/windows.rs and macos.rs (screen, input)
    ├── Live                  src/watch.rs, src/watch/, src/server/watch.rs (no model tool)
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
- `desktop`: `state` = looking | using | paused, and `program`; drives the Stop bar
- `research_step`
- `model_choice`
- `plan`: the checklist (`steps`: `step`, `status` = pending | in_progress | done)
- `model_stats`: per reply `first_token_ms`, `tokens_per_second`, `load_ms`,
  `prompt_tokens`, `cached_tokens`, `prompt_ms`, `output_tokens`, `model`, `done_reason`
- `recovery`: Kuldur stepped in (`reason`: empty, malformed, cut_off, unverified,
  unfinished_plan, history_condensed)

Confirmation requests carry an ID, action, reason and whether a human is mandatory.
The server maps replies back to the synchronous sandbox gate. A decline, cancellation
or UI disconnect fails closed.

## Agent flow

1. A new user message creates a fresh `TurnState`.
2. Every request starts with the same bytes: system prompt, then all tool schemas.
   Ollama reuses that part of the prompt, so nothing variable (time, step, tier) goes
   in it. On a plain discussion turn, tools that change files are refused instead of
   being left out.
3. History only grows at the end. When it outgrows the context it is condensed once to
   about half: the current request and newest steps stay, older ones become short notes
   without any tool output.
4. Ollama streams tokens and returns native or recovered known tool calls.
5. Every tool call enters the single dispatcher.
6. The dispatcher verifies the permissions fingerprint, asks the sandbox for a
   verdict, authorizes it, runs the tool, and writes the audit record.
7. The result is returned to the model until it answers, is cancelled, repeats a call,
   or reaches the step limit (then it is asked for a summary of what is left).
8. Empty, cut-off or unreadable replies are retried. A claim of success after unchecked
   code changes, or an answer while `update_plan` has open steps, is questioned once.

The model is picked in `src/models.rs`: Balanced for nearly everything, Deep only for
clearly hard coding or by the owner's choice. All requests to a model use the same
`num_ctx`, because Ollama reloads the model when it changes.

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
- Audit records never contain file bodies, edit text, text typed into programs or
  screen contents.
- Desktop control is off by default, and its tools are then not offered. Its approval
  (per program, per job) can only come from a person, never `auto_approve` or `--yes`.
- The window in front is checked right before every desktop input. The owner's own
  mouse or keyboard use pauses Kuldur, and Stop ends the input at once.
- On macOS nothing on the desktop works until the owner has granted both Accessibility
  and Screen Recording; Kuldur only checks and never asks for them. A program is known
  by bundle id and path, and one without a bundle id or of another user is refused. A
  screen picture is drawn from the allowed windows only, and then blacked out as on
  Windows. While any program takes a password (secure input), Kuldur sends nothing.
- Permission saves cannot race an active turn; new turns clone the newly validated
  sandbox only after the owner update completes.
- Non-loopback serving requires `--allow-lan` plus `KULDUR_AUTH_TOKEN`. Successful login
  creates an HttpOnly, same-site session cookie, and WebSocket upgrades require it.
- Browser origins must match the configured local origin or the request's own Host.
- Terminal filtering is a guard rail. Strong isolation requires a restricted OS user
  or VM.

## The browser

- `browser_search` opens one engine (DuckDuckGo, then Bing, then Mojeek), and reads the top results in
  hidden tabs at the same time. An engine that shows a bot check is skipped for ten minutes and named in the result.
- A page is ready when its text has stopped changing, not when every picture and advert has loaded.
- Elements are numbered on read. A number keeps its meaning until the tab shows another page.
- An action is described to the owner, checked again right before it happens, and answered with what changed.
- Closed shadow roots cannot be read. Frames smaller than about 110 x 110 pixels are left out.

## Live

```text
computer sound ─┐                                             ┌─► captions in the interface
                ├─► cut at pauses ─► waiting list ─► whisper ─┤
microphone ─────┘   (cut.rs)        (3 per source)            ├─► timeline ─► notes with a message
window / screen ─► changed? ─► read its text ─► new lines ────┤
                       └─► too little text ─► vision model ───┘
```

- One session at most. It belongs to the `/ws/live` connection that started it, so it
  ends when that window closes. Nothing new can be switched on during a model turn;
  switching off always works.
- Backlog: at most three pieces of sound wait per source and the oldest is dropped. The
  watcher keeps no pictures, so the next look always uses the newest one.
- A small picture is compared once a second; text is read only after a change, and less
  often while a video plays. The vision model gets at most one look per 20 seconds (120
  when it pushes the chat model off the graphics card), only when chat has been quiet for
  10 seconds, and a chat message interrupts it.
- `run_agent_with` puts the notes next to the owner's message in the request only, so the
  reusable start of the prompt and the saved history do not change.
- Hands-free speech becomes a normal chat message, sent by the window that started Live.
  Sound that may come from the loudspeaker, or that is said during a job, is not sent.

## Current limitations

- The terminal and path design has Windows tests; macOS behavior is not physically
  verified yet.
- The discussion classifier is intentionally small and deterministic.
- The 18 GB model cold-load can take several minutes and leaves very little free RAM.
- Browser cancellation is cooperative and takes effect at the next model stream or
  confirmation boundary.
- LAN mode is authenticated but remains plain HTTP; use it only on a trusted network.
- Memory and skills tools are not registered until their milestones are built.

## Desktop control on macOS

- `src/desktop/macos_rules.rs` holds everything that needs no Mac (lists, key codes,
  words for controls, see-through windows) and is tested on every system.
  `src/desktop/macos.rs` holds the calls to macOS.
- Places are in points, one coordinate system for all monitors. A `Frame` may have more
  pixels than points (Retina); `hide` converts and rounds outwards.
- "ctrl" and "cmd" both mean Command, except Control+Tab. Letters are looked up in the
  owner's keyboard layout.
- Windows on another Space are not listed. The menu bar cannot be used, only shortcuts.
- Kuldur's own input carries a mark; any other input counts as the owner's.
- `_AXUIElementGetWindow` is a private macOS function, looked up while running. If a
  later macOS drops it, reading and using windows fails with a message.
- Pictures use `CGWindowListCreateImageFromArray`, deprecated since macOS 14. The
  replacement, ScreenCaptureKit, takes single pictures only from macOS 14 on.
