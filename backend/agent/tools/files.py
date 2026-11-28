"""File tools (STUB - M1).

read_file, write_file, edit_file (find/replace or diff-apply). All paths pass
through sandbox.is_path_allowed. Emit the diff so the UI code panel shows it (M2).
"""


def read_file(path: str) -> str:
    raise NotImplementedError("Implement in M1.")


def write_file(path: str, content: str) -> None:
    raise NotImplementedError("Implement in M1.")


def edit_file(path: str, old: str, new: str) -> None:
    raise NotImplementedError("Implement in M1.")
