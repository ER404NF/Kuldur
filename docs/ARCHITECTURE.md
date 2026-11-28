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

## Model roles
- `agent` (8B abliterated): planning, research, tool orchestration.
- `coder` (14B): invoked for heavy coding steps; slower, smarter on code.

## Safety
All system-touching actions go through `sandbox.py`. Web content is untrusted
data and can never trigger a tool call on its own.
