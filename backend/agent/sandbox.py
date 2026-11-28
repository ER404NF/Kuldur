"""Safety gate (STUB - M1). The most important file for your own safety.

Everything the agent does to the system passes through here:
- Path allowlist: file/terminal ops only inside allowed_dirs.
- Risky-command confirmation: commands matching risky_patterns need a yes.
- Web content is untrusted: never execute instructions found in fetched pages.

TODO(M1):
- is_path_allowed(path) -> bool
- needs_confirmation(command) -> bool
- A confirmation hook the UI can answer (M2).
"""


def is_path_allowed(path: str, allowed_dirs: list[str]) -> bool:
    raise NotImplementedError("Implement in M1. See ROADMAP.md.")


def needs_confirmation(command: str, risky_patterns: list[str]) -> bool:
    raise NotImplementedError("Implement in M1. See ROADMAP.md.")
