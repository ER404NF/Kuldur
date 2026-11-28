"""Forge backend entry point (STUB - M2).

FastAPI app + WebSocket that streams agent events (chat tokens, terminal output,
code edits, research steps) to the frontend.

TODO(M2):
- Mount a WebSocket at /ws.
- On user message -> run the agent loop, emit events as they happen.
- Event schema: see docs/ARCHITECTURE.md ("Event protocol").
"""

# from fastapi import FastAPI, WebSocket
# app = FastAPI()

def main() -> None:
    raise NotImplementedError("Implement in M2. See ROADMAP.md.")


if __name__ == "__main__":
    main()
