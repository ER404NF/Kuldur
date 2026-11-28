# Architecture

```
                 +--------------------+
   Browser  <--> |  Frontend (M2)     |  chat + terminal/code/research panels
                 +--------- ws --------+
                            |
                 +--------- v --------+
                 |  Backend (FastAPI) |  backend/main.py
                 |  - agent loop      |  backend/agent/loop.py
                 |  - sandbox gate    |  backend/agent/sandbox.py
                 +----+----+----+-----+
                      |    |    |    |
             terminal | files| web | memory   backend/agent/tools/*
                      |    |    |    |
                 +----v----v----v----v-----+
   Ollama <----- |  models.py (agent/coder)|  localhost:11434
                 +-------------------------+
                            |
                 Brain (Obsidian vault) + Skills
```

## Event protocol (backend -> frontend, over WebSocket)
JSON events, one per message:
- `{"type":"chat_token","text":"..."}`
- `{"type":"terminal_output","text":"..."}`
- `{"type":"code_edit","path":"...","diff":"..."}`
- `{"type":"research_step","action":"search|open","detail":"...","text":"..."}`
- `{"type":"confirm_request","id":"...","command":"..."}`  (UI replies yes/no)
- `{"type":"done"}`

Additional events (M1+): `tool_call`, `tool_result`, `error`, `step_limit`.
`confirm_request` also carries `reason` and whether a human is required (auto-approve
cannot answer it).

## Model
One local model (abliterated Qwen3-Coder 30B) serves every role; `models.chat(role=...)`
keeps the argument so a second model can return. `num_ctx` 8192.

## Safety layers (all in backend/agent/)
- `permissions.py`: loads `config/permissions.yaml` once; fingerprint check on every tool
  call (tamper -> restore + refuse + log); `AuditLog`; per-turn `TurnState`
  (`declined`, `tainted`).
- `sandbox.py`: path resolution (symlinks/junctions followed) -> protected-path check ->
  folder level -> verdict allow/confirm/deny; command classification (deny list, delete
  commands, settings/code/log names, git, risky patterns, paths outside configured folders);
  `authorize()` applies decline-block, auto-approve rules and the confirm hook.
- `tools/__init__.py`: `dispatch()` is the single entry for tools; never raises; audits.
- Web content (M3) is untrusted data: it taints the turn and can never trigger a tool call.
