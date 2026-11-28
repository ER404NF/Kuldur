import subprocess

import pytest

from backend.agent.sandbox import Sandbox


@pytest.fixture
def sb(tmp_path):
    ws = tmp_path / "workspace"
    ws.mkdir()
    (tmp_path / "workspace2").mkdir()  # sibling sharing a name prefix
    (tmp_path / "secret.txt").write_text("secret")
    return Sandbox(ws, [ws], ["curl"], True), tmp_path


# ---- file paths: hard boundary ---------------------------------------------
def test_relative_inside_ok(sb):
    s, tp = sb
    assert s.resolve_path("a/b.txt") == (tp / "workspace" / "a" / "b.txt").resolve()


@pytest.mark.parametrize("bad", [
    r"..\secret.txt", "../secret.txt", "a/../../secret.txt", "", "   ",
    r"\\server\share\x", "//server/share/x", r"\\?\C:\Windows", "C:foo",
    "file.txt:hidden", "x\x00y",
])
def test_blocked_forms(sb, bad):
    s, _ = sb
    with pytest.raises(PermissionError):
        s.resolve_path(bad)


def test_absolute_outside_blocked(sb):
    s, tp = sb
    with pytest.raises(PermissionError):
        s.resolve_path(str(tp / "secret.txt"))
    with pytest.raises(PermissionError):
        s.resolve_path(r"C:\Windows\System32\drivers\etc\hosts")


def test_prefix_sibling_blocked(sb):
    s, tp = sb
    with pytest.raises(PermissionError):
        s.resolve_path(str(tp / "workspace2" / "x.txt"))


def test_case_insensitive_absolute_inside_ok(sb):
    s, tp = sb
    assert s.is_path_allowed(str(tp / "WORKSPACE" / "x.txt").upper())


def test_junction_escape_blocked(sb):
    s, tp = sb
    link = tp / "workspace" / "link"
    r = subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(tp)], capture_output=True)
    if r.returncode != 0:
        pytest.skip("cannot create junction")
    with pytest.raises(PermissionError):
        s.resolve_path("link/secret.txt")


def test_workspace_itself_allowed(sb):
    s, _ = sb
    assert s.is_path_allowed(".")


# ---- commands ----------------------------------------------------------------
@pytest.mark.parametrize("cmd", [
    "python hello.py", "dir", "git status", "echo hi", "pytest -q",
    "Get-Content notes.txt", "python -m unittest",
])
def test_safe_commands_allowed(sb, cmd):
    assert sb[0].check_command(cmd).action == "allow", cmd


@pytest.mark.parametrize("cmd", [
    "curl http://x", "Invoke-WebRequest http://x", "iwr http://x", "git push origin main",
    "shutdown /s", "Stop-Process -Name chrome", "powershell -enc AAAA", "pip install foo",
    "sudo ls", "git reset --hard HEAD~1", "git commit --amend && git push -f",
    "python -c \"import shutil; shutil.rmtree('x')\"",
])
def test_risky_commands_confirm(sb, cmd):
    assert sb[0].check_command(cmd).action == "confirm", cmd


@pytest.mark.parametrize("cmd", [
    "del x.txt", "rm -rf .", "Remove-Item -Recurse .", "ri foo", "rd /s foo", "erase a",
    "echo hi; del x", "echo hi && rm x", "RM -r foo", "rmdir /s foo", "unlink a", "shred -u a",
])
def test_shell_deletes_denied_use_delete_file_tool(sb, cmd):
    v = sb[0].check_command(cmd)
    assert v.action == "deny" and "delete_file" in v.reason, cmd


@pytest.mark.parametrize("cmd", ["python rm.py", "type del.txt", "echo norm", "dir ri.txt", "python term.py"])
def test_delete_pattern_has_no_false_positives(sb, cmd):
    assert sb[0].check_command(cmd).action == "allow", cmd


@pytest.mark.parametrize("cmd", [
    r"type C:\Windows\win.ini", r"Get-Content D:\Other\file.txt", r"dir ..\..",
    "cat ~/.ssh/id_rsa", r"type %USERPROFILE%\x", "echo $env:APPDATA", r"dir \\server\share",
])
def test_outside_references_confirm(sb, cmd):
    assert sb[0].check_command(cmd).action == "confirm", cmd


def test_inside_absolute_path_ok(sb):
    s, tp = sb
    assert s.check_command(f'type "{tp / "workspace" / "a.txt"}"').action == "allow"


@pytest.mark.parametrize("cmd", [
    "format c: /q", "Format-Volume -DriveLetter C", "diskpart", "bcdedit /set x",
])
def test_denied(sb, cmd):
    assert sb[0].check_command(cmd).action == "deny", cmd


def test_empty_denied(sb):
    assert sb[0].check_command("  ").action == "deny"


def test_formatted_is_not_format(sb):
    assert sb[0].check_command("echo formatted").action == "allow"


def test_authorize_fails_closed_without_hook(sb):
    ok, why = sb[0].authorize_command("curl http://x", None)
    assert not ok and "confirmation" in why


def test_authorize_decline_and_accept(sb):
    assert sb[0].authorize_command("curl http://x", lambda c, r: False)[0] is False
    assert sb[0].authorize_command("curl http://x", lambda c, r: True)[0] is True


def test_deny_cannot_be_confirmed(sb):
    assert sb[0].authorize_command("diskpart", lambda c, r: True)[0] is False
