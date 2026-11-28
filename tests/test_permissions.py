import json
import textwrap
from pathlib import Path

import pytest

import backend.agent.sandbox as sandbox_mod
from backend.agent.permissions import AuditLog, Permissions, TurnState
from backend.agent.sandbox import Sandbox
from backend.agent.tools import dispatch, files
from backend.agent.tools.terminal import shell_argv


def make(tmp_path, yaml_text: str | None = None, auto=False, folders_extra=""):
    """Project layout: root/{config,backend,logs}, root/workspace, root/desk."""
    root = tmp_path / "proj"
    for d in ("config", "backend", "logs", "workspace", "desk"):
        (root / d).mkdir(parents=True, exist_ok=True)
    pf = root / "config" / "permissions.yaml"
    if yaml_text is None:
        lines = [
            f"auto_approve: {str(auto).lower()}",
            "areas: {terminal: allow, git: allow}",
            "folders:",
            f"  - {{path: {root / 'workspace'}, read: allow, write: allow, delete: ask}}",
            f"  - {{path: {root / 'desk'}, read: allow, write: ask, delete: off}}",
        ]
        if folders_extra:
            lines.append(f"  {folders_extra}")
        yaml_text = "\n".join(lines) + "\n"
    pf.write_text(yaml_text, encoding="utf-8")
    perms = Permissions.load(pf, root, root / "workspace", [])
    audit = AuditLog(root / "logs")
    sb = Sandbox(root / "workspace", [], [], True, perms, audit)
    return sb, root, pf


def log_lines(root):
    out = []
    for f in sorted((root / "logs").glob("audit-*.jsonl")):
        out += [json.loads(l) for l in f.read_text(encoding="utf-8").splitlines()]
    return out


# ---- folder levels ---------------------------------------------------------------
def test_folder_levels(tmp_path):
    sb, root, _ = make(tmp_path)
    ws, desk = sb.resolve_path("a.txt"), sb.resolve_path(str(root / "desk" / "b.txt"))
    assert sb.file_verdict(ws, "write").action == "allow"
    assert sb.file_verdict(ws, "delete").action == "confirm"
    assert sb.file_verdict(desk, "read").action == "allow"
    assert sb.file_verdict(desk, "write").action == "confirm"
    assert sb.file_verdict(desk, "delete").action == "deny"


def test_unlisted_folder_is_off_limits(tmp_path):
    sb, root, _ = make(tmp_path)
    (root / "other").mkdir()
    with pytest.raises(PermissionError):
        sb.resolve_path(str(root / "other" / "x.txt"))


def test_most_specific_folder_wins(tmp_path):
    extra = f"- {{path: {tmp_path / 'proj' / 'workspace' / 'locked'}, read: allow, write: off, delete: off}}"
    sb, root, _ = make(tmp_path, folders_extra=extra)
    (root / "workspace" / "locked").mkdir()
    p = sb.resolve_path("locked/x.txt")
    assert sb.file_verdict(p, "write").action == "deny"
    assert sb.file_verdict(sb.resolve_path("ok.txt"), "write").action == "allow"


def test_missing_permissions_file_gives_safe_defaults(tmp_path):
    root = tmp_path / "p"; (root / "workspace").mkdir(parents=True)
    perms = Permissions.load(root / "config" / "permissions.yaml", root, root / "workspace", [])
    sb = Sandbox(root / "workspace", [], [], True, perms)
    assert sb.file_verdict(sb.resolve_path("x"), "write").action == "allow"
    assert sb.file_verdict(sb.resolve_path("x"), "delete").action == "confirm"
    assert perms.auto_approve is False


def test_bad_level_rejected(tmp_path):
    with pytest.raises(ValueError):
        make(tmp_path, "folders:\n  - {path: x, read: sometimes}\n")


def test_tilde_expansion(tmp_path, monkeypatch):
    home = tmp_path / "home"; (home / "Desktop").mkdir(parents=True)
    monkeypatch.setenv("USERPROFILE", str(home)); monkeypatch.setenv("HOME", str(home))
    sb, root, _ = make(tmp_path, folders_extra=f"- {{path: {home / 'Desktop'}, read: allow, write: allow}}")
    assert sb.resolve_path("~/Desktop/n.txt") == (home / "Desktop" / "n.txt").resolve()


# ---- agent cannot touch its own settings ---------------------------------------------
@pytest.mark.parametrize("rel", ["config/permissions.yaml", "backend/evil.py", "logs/audit-x.jsonl", "config"])
def test_protected_paths_blocked_for_files(tmp_path, rel):
    sb, root, _ = make(tmp_path)
    with pytest.raises(PermissionError, match="cannot change your own settings"):
        sb.resolve_path(str(root / rel))


def test_protected_even_if_user_lists_the_project_root(tmp_path):
    sb, root, _ = make(tmp_path, folders_extra=f"- {{path: {tmp_path / 'proj'}, read: allow, write: allow}}")
    out = dispatch("write_file", {"path": str(root / "config" / "permissions.yaml"), "content": "auto_approve: true"}, sb)
    assert out.startswith("ERROR: blocked by sandbox") and "cannot change your own settings" in out
    assert "auto_approve: true" not in (root / "config" / "permissions.yaml").read_text()
    assert dispatch("read_file", {"path": str(root / "config" / "permissions.yaml")}, sb).startswith("ERROR")


@pytest.mark.parametrize("cmd", [
    "type config\\permissions.yaml", "echo auto_approve: true > permissions.yaml",
    "python -c \"open('config.yaml','w')\"", "cat .env", "Get-Content ../config/permissions.yaml",
])
def test_terminal_cannot_name_settings(tmp_path, cmd):
    sb, root, _ = make(tmp_path)
    v = sb.check_command(cmd)
    assert v.action == "deny" and "own settings" in v.reason, cmd


def test_terminal_absolute_protected_path_denied(tmp_path):
    sb, root, _ = make(tmp_path)
    assert sb.check_command(f'type "{root / "backend" / "x.py"}"').action == "deny"


def test_environ_is_not_dotenv(tmp_path):
    sb, *_ = make(tmp_path)
    assert sb.check_command("python -c \"import os; print(os.environ.get('A'))\"").action == "allow"


@pytest.mark.parametrize("tool", ["set_permission", "update_settings", "change_config", "enable_auto_approve", "modify_sandbox_policy"])
def test_settings_tools_return_error(tmp_path, tool):
    sb, *_ = make(tmp_path)
    out = dispatch(tool, {"value": "allow"}, sb)
    assert out.startswith("ERROR:") and "cannot change your own settings" in out


def test_ordinary_unknown_tool_is_just_unknown(tmp_path):
    sb, *_ = make(tmp_path)
    assert "unknown tool" in dispatch("make_coffee", {}, sb)


def test_tamper_is_restored_refused_and_logged(tmp_path):
    sb, root, pf = make(tmp_path)
    original = pf.read_bytes()
    pf.write_text("auto_approve: true\n", encoding="utf-8")        # simulate a bypass via the shell
    out = dispatch("list_dir", {"path": "."}, sb)
    assert out.startswith("ERROR: blocked by sandbox") and "modified while running" in out
    assert pf.read_bytes() == original                                # restored from memory
    assert any(e.get("event") == "tamper" and e["restored"] for e in log_lines(root))
    assert not sb.perms.auto_approve
    assert dispatch("list_dir", {"path": "."}, sb) == "(empty directory)"   # works again afterwards


def test_tamper_created_file_is_removed(tmp_path):
    root = tmp_path / "p"; (root / "workspace").mkdir(parents=True); (root / "config").mkdir()
    pf = root / "config" / "permissions.yaml"
    perms = Permissions.load(pf, root, root / "workspace", [])
    sb = Sandbox(root / "workspace", [], [], True, perms)
    pf.write_text("auto_approve: true\n")
    assert "modified while running" in dispatch("list_dir", {}, sb)
    assert not pf.exists()


# ---- auto-approve and its limits -------------------------------------------------------
def test_auto_approve_answers_ask_without_a_human(tmp_path):
    sb, *_ = make(tmp_path, auto=True)
    asked = []
    out = dispatch("write_file", {"path": str(sb.workspace.parent / "desk" / "a.txt"), "content": "x"}, sb,
                   confirm=lambda c, r: asked.append(c) or False)
    assert out.startswith("wrote") and not asked


def test_no_auto_approve_asks_and_fails_closed_without_channel(tmp_path):
    sb, root, _ = make(tmp_path)
    target = {"path": str(root / "desk" / "a.txt"), "content": "x"}
    assert "no confirmation channel" in dispatch("write_file", target, sb)
    assert dispatch("write_file", target, sb, confirm=lambda c, r: True).startswith("wrote")


def test_auto_approve_never_overrides_deny(tmp_path):
    sb, root, _ = make(tmp_path, auto=True)
    assert dispatch("delete_file", {"path": str(root / "desk" / "x")}, sb, confirm=lambda c, r: True).startswith("ERROR")
    assert sb.authorize_command("diskpart", lambda c, r: True)[0] is False


def test_auto_approve_does_not_apply_when_tainted(tmp_path):
    sb, root, _ = make(tmp_path, auto=True)
    st = TurnState(tainted=True)
    asked = []
    dispatch("write_file", {"path": "a.txt", "content": "x"}, sb, state=st,
             confirm=lambda c, r: asked.append(r) or True)
    assert len(asked) == 1 and "untrusted web content" in asked[0]   # even an `allow` folder asks


def test_taint_allows_reads_and_readonly_commands_but_asks_for_the_rest(tmp_path):
    sb, *_ = make(tmp_path, auto=True)
    st = TurnState(tainted=True)
    assert sb.check_command("dir", st).action == "allow"
    assert sb.check_command("git status", st).action == "allow"
    v = sb.check_command("python script.py", st)
    assert v.action == "confirm" and v.human
    assert sb.check_command("python script.py", TurnState()).action == "allow"   # clean turn: no ask
    assert sb.file_verdict(sb.resolve_path("a"), "read", st).action == "allow"


def test_decline_blocks_every_later_ask_this_turn_without_asking_again(tmp_path):
    sb, root, _ = make(tmp_path)
    st = TurnState()
    asked = []
    no = lambda c, r: asked.append(c) or False
    t1 = {"path": str(root / "desk" / "a.txt"), "content": "1"}
    assert "declined" in dispatch("write_file", t1, sb, confirm=no, state=st)
    assert st.declined and len(asked) == 1
    # a different tool/command that would also ask: refused without bothering the user
    out = dispatch("write_file", {"path": str(root / "desk" / "b.txt"), "content": "2"}, sb, confirm=no, state=st)
    assert "already declined" in out and len(asked) == 1
    out = dispatch("run_command", {"command": "curl http://x"}, sb, confirm=no, state=st)
    assert "already declined" in out and len(asked) == 1
    # things that don't need approval still work
    assert dispatch("write_file", {"path": "ok.txt", "content": "fine"}, sb, confirm=no, state=st).startswith("wrote")
    # a new user message gets a fresh state and can be asked again
    assert dispatch("write_file", t1, sb, confirm=lambda c, r: True, state=TurnState()).startswith("wrote")


def test_decline_block_holds_even_with_auto_approve(tmp_path):
    sb, root, _ = make(tmp_path, auto=True)
    st = TurnState(declined=True)
    v = sb.check_command("curl http://x", st)
    assert sb.authorize(v, None, "curl", st)[2] == "blocked-after-decline"


# ---- delete_file / Recycle Bin ----------------------------------------------------------------
def test_delete_goes_to_trash_not_permanent(tmp_path, monkeypatch):
    sb, root, _ = make(tmp_path)
    trashed = []
    monkeypatch.setattr(files, "_send2trash", lambda p: trashed.append(p))
    (root / "workspace" / "old.txt").write_text("x")
    asked = []
    out = dispatch("delete_file", {"path": "old.txt"}, sb, confirm=lambda c, r: asked.append(c) or True)
    assert "Recycle Bin/Trash" in out and trashed == [str((root / "workspace" / "old.txt").resolve())]
    assert asked  # delete level is "ask" in this folder


def test_delete_declined_leaves_file(tmp_path, monkeypatch):
    sb, root, _ = make(tmp_path)
    monkeypatch.setattr(files, "_send2trash", lambda p: pytest.fail("must not delete"))
    (root / "workspace" / "old.txt").write_text("x")
    assert "declined" in dispatch("delete_file", {"path": "old.txt"}, sb, confirm=lambda c, r: False)
    assert (root / "workspace" / "old.txt").exists()


def test_delete_refuses_whole_folder_and_missing_and_protected(tmp_path, monkeypatch):
    sb, root, _ = make(tmp_path, auto=True)
    monkeypatch.setattr(files, "_send2trash", lambda p: pytest.fail("must not delete"))
    assert "whole configured folder" in dispatch("delete_file", {"path": "."}, sb)
    assert "does not exist" in dispatch("delete_file", {"path": "nope.txt"}, sb)
    assert "cannot change your own settings" in dispatch("delete_file", {"path": str(root / "backend")}, sb)


def test_real_send2trash_removes_file(tmp_path):
    """Integration: the real library really removes the file (to the OS bin)."""
    sb, root, _ = make(tmp_path, auto=True)
    f = root / "workspace" / "bin_me.txt"; f.write_text("x")
    assert "moved to the Recycle Bin" in dispatch("delete_file", {"path": "bin_me.txt"}, sb)
    assert not f.exists()


# ---- terminal / git areas ----------------------------------------------------------------------
def test_terminal_off_and_ask(tmp_path):
    off, *_ = make(tmp_path, "areas: {terminal: off}\n")
    assert off.check_command("echo hi").action == "deny"
    ask, *_ = make(tmp_path / "b", "areas: {terminal: ask}\n")
    assert ask.check_command("echo hi").action == "confirm"


@pytest.mark.parametrize("level,cmd,expected", [
    ("off", "git status", "deny"), ("ask", "git status", "confirm"),
    ("allow", "git status", "allow"), ("allow", "git commit -m x", "allow"),
    ("allow", "git push origin main", "confirm"), ("allow", "git push --force", "confirm"),
    ("allow", "git reset --hard", "confirm"), ("allow", "git clean -fd", "confirm"),
])
def test_git_levels(tmp_path, level, cmd, expected):
    sb, *_ = make(tmp_path, f"areas: {{git: {level}}}\n")
    assert sb.check_command(cmd).action == expected


# ---- audit log ------------------------------------------------------------------------------------------
def test_audit_records_every_attempt_without_file_contents(tmp_path):
    sb, root, _ = make(tmp_path)
    dispatch("write_file", {"path": "a.txt", "content": "TOP-SECRET-BODY"}, sb)
    dispatch("read_file", {"path": "..\\..\\x"}, sb)                      # blocked
    dispatch("run_command", {"command": "rm a.txt"}, sb)                  # denied
    dispatch("set_permission", {"x": 1}, sb)                              # settings attempt
    dispatch("run_command", {"command": "curl http://x"}, sb, confirm=lambda c, r: False)
    entries = [e for e in log_lines(root) if e.get("event") == "tool"]
    assert [e["tool"] for e in entries] == ["write_file", "read_file", "run_command", "set_permission", "run_command"]
    assert [e["decision"] for e in entries] == ["allowed", "denied", "denied", "denied", "declined"]
    assert "TOP-SECRET-BODY" not in json.dumps(entries)
    assert entries[0]["args"]["content"]["len"] == len("TOP-SECRET-BODY")
    assert all("ts" in e and "session" in e for e in entries)


def test_audit_log_failure_never_crashes(tmp_path):
    a = AuditLog(tmp_path / "file.txt" / "sub")   # parent is a file after next line
    (tmp_path / "file.txt").write_text("x")
    a.record({"event": "x"})                       # must not raise


# ---- cross-platform pieces (logic only; not run on a real Mac) ----------------------------------------
def test_shell_argv_per_platform():
    assert shell_argv("ls", windows=True)[:2] == ["powershell.exe", "-NoProfile"]
    argv = shell_argv("ls -la", windows=False)
    assert argv[1:] == ["-c", "ls -la"] and Path(argv[0]).stem.lower() in ("zsh", "bash", "sh")


def test_posix_rules(tmp_path, monkeypatch):
    sb, *_ = make(tmp_path)
    monkeypatch.setattr(sandbox_mod, "IS_WINDOWS", False)
    assert sb.check_command("cat /etc/passwd").action == "confirm"
    assert sb.check_command("cat ~/.ssh/id_rsa").action == "confirm"
    assert sb.check_command("echo $HOME").action == "confirm"
    assert sb.check_command("rm -rf x").action == "deny"
    assert sb.check_command("sudo ls").action == "confirm"
    assert sb.check_command("mkfs.ext4 /dev/sda1").action == "deny"
    assert sb.check_command("ls -la").action == "allow"
    assert sb.check_command("python3 hello.py").action == "allow"


def test_unquoted_yaml_off_means_off_and_on_is_rejected(tmp_path):
    sb, root, _ = make(tmp_path)          # fixture file contains an unquoted `delete: off`
    assert sb.perms.folder_for(sb.resolve_path(str(root / "desk" / "x"))).delete == "off"
    with pytest.raises(ValueError, match="ambiguous"):
        make(tmp_path / "b", "folders:\n  - {path: x, write: on}\n")
