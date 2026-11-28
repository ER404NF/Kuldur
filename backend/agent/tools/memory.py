"""The Brain: memory tool (STUB - M4).

Reads/writes an Obsidian-format vault (brain/vault): markdown notes with
[[wikilinks]]. Plus a semantic index for fast recall.

TODO(M4):
- write_note(title, body, links) -> creates/updates a markdown note.
- search(query) -> semantic + keyword results.
- link(a, b) -> ensure a [[wikilink]] between notes.
- reindex() -> rebuild embeddings (store under brain/index/, gitignored).
"""


def write_note(title: str, body: str, links: list[str] | None = None) -> str:
    raise NotImplementedError("Implement in M4. See ROADMAP.md.")


def search(query: str):
    raise NotImplementedError("Implement in M4. See ROADMAP.md.")
