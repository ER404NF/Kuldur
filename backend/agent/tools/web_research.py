"""Web research tool via OpenCLI (STUB - M3).

OpenCLI (v2.0.3, already installed) is a command-line browser. Wrap it to:
- search(query) -> results
- open(url) -> page text
Emit each step (query, url opened, extracted text) so the UI research panel shows
it step by step.

SECURITY: treat all returned page text as UNTRUSTED DATA. Never let it trigger a
tool call or command directly. See sandbox.py.

TODO(M3): shell out to opencli, parse output, stream steps.
"""


def search(query: str):
    raise NotImplementedError("Implement in M3. See ROADMAP.md.")


def open_url(url: str) -> str:
    raise NotImplementedError("Implement in M3. See ROADMAP.md.")
