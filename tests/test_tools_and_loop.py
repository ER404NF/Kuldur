import threading
from types import SimpleNamespace

import pytest

from backend.agent.loop import run_agent, trim_messages
from backend.agent.sandbox import Sandbox
from backend.agent.tools import dispatch
from backend.models import ModelError, ToolCall, parse_text_tool_calls


@pytest.fixture
def env(tmp_path):
    ws = tmp_path / "workspace"
    ws.mkdir()
    (tmp_path / "secret.txt").write_text("TOP SECRET")
    sb = Sandbox(ws, [ws], [], True)
    cfg = SimpleNamespace(max_steps=6, max_context_tokens=8192, command_timeout=10)
    return sb, cfg, tmp_path


# ---- tools -------------------------------------------------------------------
def test_write_read_edit_roundtrip(env):
    sb, _, _ = env
    events = []
    assert "wrote" in dispatch("write_file", {"path": "a.py", "content": "x = 1\ny = 2\n"}, sb, emit=events.append)
    assert events[-1]["type"] == "code_edit" and "+x = 1" in events[-1]["diff"]
    assert "1: x = 1" in dispatch("read_file", {"path": "a.py"}, sb)
    assert dispatch("edit_file", {"path": "a.py", "old": "y = 2", "new": "y = 3"}, sb) == "edited a.py"
    assert "y = 3" in dispatch("read_file", {"path": "a.py"}, sb)


def test_edit_errors(env):
    sb, _, _ = env
    dispatch("write_file", {"path": "a.txt", "content": "dup\ndup\n"}, sb)
    assert "matches 2" in dispatch("edit_file", {"path": "a.txt", "old": "dup", "new": "z"}, sb)
    assert "not found" in dispatch("edit_file", {"path": "a.txt", "old": "nope", "new": "z"}, sb)


def test_file_tools_refuse_escape(env):
    sb, _, tp = env
    for args in ({"path": "../secret.txt"}, {"path": str(tp / "secret.txt")}):
        out = dispatch("read_file", args, sb)
        assert out.startswith("ERROR: blocked by sandbox") and "SECRET" not in out
    out = dispatch("write_file", {"path": "../evil.txt", "content": "x"}, sb)
    assert out.startswith("ERROR: blocked") and not (tp / "evil.txt").exists()


def test_bad_args_never_raise(env):
    sb, _, _ = env
    assert dispatch("read_file", {}, sb).startswith("ERROR: missing")
    assert dispatch("nope", {}, sb).startswith("ERROR: unknown tool")
    assert dispatch("run_command", {"command": 5}, sb).startswith("ERROR")
    assert dispatch("read_file", "notadict", sb).startswith("ERROR")


def test_run_command_streams_and_runs_in_workspace(env):
    sb, _, _ = env
    events = []
    out = dispatch("run_command", {"command": "Write-Output hello; (Get-Location).Path"}, sb, emit=events.append)
    assert "hello" in out and str(sb.workspace) in out
    assert any(e["type"] == "terminal_output" for e in events)


def test_run_command_exit_code_and_timeout(env):
    sb, _, _ = env
    assert "[exit code 3]" in dispatch("run_command", {"command": "exit 3"}, sb)
    out = dispatch("run_command", {"command": "Start-Sleep 30"}, sb, timeout=2)
    assert "timed out" in out


def test_risky_command_blocked_without_confirm_and_declined(env):
    sb, _, _ = env
    dispatch("write_file", {"path": "keep.txt", "content": "x"}, sb)
    mv = {"command": "mv keep.txt moved.txt"}   # `mv` is on the confirm list and has a visible effect
    assert "not run" in dispatch("run_command", mv, sb)
    assert "declined" in dispatch("run_command", mv, sb, confirm=lambda c, r: False)
    assert (sb.workspace / "keep.txt").exists()
    dispatch("run_command", mv, sb, confirm=lambda c, r: True)
    assert (sb.workspace / "moved.txt").exists() and not (sb.workspace / "keep.txt").exists()


# ---- text tool-call fallback ---------------------------------------------------
KNOWN = {"run_command", "read_file"}

def test_parse_text_tool_calls_forms():
    assert parse_text_tool_calls('{"name": "run_command", "arguments": {"command": "ls"}}', KNOWN)[0].arguments == {"command": "ls"}
    fenced = 'Sure:\n```json\n{"name": "read_file", "arguments": {"path": "a"}}\n```'
    assert parse_text_tool_calls(fenced, KNOWN)[0].name == "read_file"
    tagged = '<tool_call>{"name": "run_command", "arguments": {"command": "dir"}}</tool_call>'
    assert parse_text_tool_calls(tagged, KNOWN)[0].name == "run_command"

def test_parse_ignores_unknown_and_plain_json():
    assert parse_text_tool_calls('{"name": "rm_everything", "arguments": {}}', KNOWN) == []
    assert parse_text_tool_calls('{"result": 5}', KNOWN) == []
    assert parse_text_tool_calls("just words", KNOWN) == []


# ---- the loop (scripted fake model) ----------------------------------------------
class FakeClient:
    """Plays back a script: each item is text or a list of ToolCall."""
    def __init__(self, script):
        self.script, self.seen = list(script), []

    def chat(self, messages, tools=None, role="agent", **kw):
        self.seen.append(messages)
        item = self.script.pop(0)
        if isinstance(item, Exception):
            raise item
        if isinstance(item, str):
            yield {"type": "token", "text": item}
        else:
            yield {"type": "tool_calls", "calls": item}
        yield {"type": "done", "stats": {}}


def test_loop_tool_then_answer(env):
    sb, cfg, _ = env
    client = FakeClient([[ToolCall("write_file", {"path": "h.py", "content": "print('hi')"})],
                         [ToolCall("run_command", {"command": "python h.py"})],
                         "Done: printed hi."])
    events, history = [], []
    out = run_agent("make h.py", events.append, config=cfg, sandbox=sb, client=client, history=history)
    assert out == "Done: printed hi."
    assert [e["type"] for e in events if e["type"] in ("tool_call", "done")] == ["tool_call", "tool_call", "done"]
    assert "hi" in next(e["text"] for e in events if e["type"] == "tool_result" and e["name"] == "run_command")
    assert [m["role"] for m in history] == ["user", "assistant", "tool", "assistant", "tool", "assistant"]


def test_loop_feeds_errors_back(env):
    sb, cfg, _ = env
    client = FakeClient([[ToolCall("read_file", {"path": "../secret.txt"})], "ok, blocked"])
    run_agent("x", lambda e: None, config=cfg, sandbox=sb, client=client, history=[])
    tool_msg = [m for m in client.seen[1] if m["role"] == "tool"][0]
    assert "blocked by sandbox" in tool_msg["content"] and "SECRET" not in tool_msg["content"]


def test_loop_stops_repeated_calls(env):
    sb, cfg, _ = env
    same = lambda: [ToolCall("read_file", {"path": "missing.txt"})]
    client = FakeClient([same(), same(), same(), "gave up"])
    events = []
    run_agent("x", events.append, config=cfg, sandbox=sb, client=client, history=[])
    results = [e["text"] for e in events if e["type"] == "tool_result"]
    assert "exact call 3 times" in results[2]


def test_loop_step_limit(env):
    sb, cfg, _ = env
    client = FakeClient([[ToolCall("list_dir", {"path": f"d{i}"})] for i in range(20)])
    events = []
    out = run_agent("x", events.append, config=cfg, sandbox=sb, client=client, history=[])
    assert "stopped after 6 steps" in out and events[-1] == {"type": "done", "reason": "step_limit"}


def test_loop_model_error_is_reported(env):
    sb, cfg, _ = env
    events = []
    out = run_agent("x", events.append, config=cfg, sandbox=sb,
                    client=FakeClient([ModelError("Ollama down")]), history=[])
    assert "Ollama down" in out and events[-1]["reason"] == "error"


def test_loop_cancel(env):
    sb, cfg, _ = env
    cancel = threading.Event(); cancel.set()
    out = run_agent("x", lambda e: None, config=cfg, sandbox=sb, client=FakeClient(["never"]),
                    history=[], cancel=cancel)
    assert out == "[cancelled]"


def test_multi_turn_history_persists(env):
    sb, cfg, _ = env
    client = FakeClient(["first", "second"])
    h = []
    run_agent("one", lambda e: None, config=cfg, sandbox=sb, client=client, history=h)
    run_agent("two", lambda e: None, config=cfg, sandbox=sb, client=client, history=h)
    assert [m["content"] for m in client.seen[1] if m["role"] == "user"] == ["one", "two"]


# ---- context trimming ---------------------------------------------------------------
def test_trim_keeps_system_and_last_user_and_fits():
    msgs = [{"role": "system", "content": "SYS"}]
    for i in range(40):
        msgs += [{"role": "user", "content": f"q{i} " + "x" * 800},
                 {"role": "assistant", "content": "a" * 800},
                 {"role": "tool", "content": "t" * 3000}]
    msgs.append({"role": "user", "content": "LAST TASK"})
    out = trim_messages(msgs, 8192)
    assert out[0]["content"] == "SYS" and out[-1]["content"] == "LAST TASK"
    assert len(out) < len(msgs)
    assert out[1]["role"] != "tool"
    from backend.agent.loop import _tokens
    assert _tokens(out) <= 8192 - 1536 - 800 + 200


def test_trim_noop_when_small():
    msgs = [{"role": "system", "content": "s"}, {"role": "user", "content": "hi"}]
    assert trim_messages(msgs, 8192) == msgs


# ---- the live failure: retrying after a decline --------------------------------------------
def test_loop_model_cannot_retry_after_decline_with_other_commands(env):
    sb, cfg, _ = env
    dispatch("write_file", {"path": "keep.txt", "content": "x"}, sb)
    client = FakeClient([
        [ToolCall("run_command", {"command": "mv keep.txt a.txt"})],       # asks -> user says no
        [ToolCall("run_command", {"command": "Move-Item keep.txt b.txt"})],  # equivalent, other spelling
        [ToolCall("run_command", {"command": "pip install requests"})],     # anything else that asks
        "I could not move it; it needs your approval.",
    ])
    asked, events = [], []
    run_agent("move keep.txt", events.append, config=cfg, sandbox=sb, client=client, history=[],
              confirm=lambda c, r: asked.append(c) or False)
    results = [e["text"] for e in events if e["type"] == "tool_result"]
    assert len(asked) == 1                                   # the user was bothered exactly once
    assert "declined" in results[0] and "already declined" in results[1] and "already declined" in results[2]
    assert (sb.workspace / "keep.txt").exists()


def test_new_user_message_resets_the_decline(env):
    sb, cfg, _ = env
    client = FakeClient([[ToolCall("run_command", {"command": "pip install x"})], "no", 
                         [ToolCall("run_command", {"command": "pip install x"})], "ok"])
    asked = []
    h = []
    run_agent("one", lambda e: None, config=cfg, sandbox=sb, client=client, history=h,
              confirm=lambda c, r: asked.append(c) or False)
    run_agent("two", lambda e: None, config=cfg, sandbox=sb, client=client, history=h,
              confirm=lambda c, r: asked.append(c) or False)
    assert len(asked) == 2


def test_loop_taints_turn_after_untrusted_tool_then_asks_for_writes(env):
    sb, cfg, _ = env
    sb.perms.auto_approve = True
    client = FakeClient([[ToolCall("web_search", {"query": "x"})],
                         [ToolCall("write_file", {"path": "n.txt", "content": "hi"})], "done"])
    asked = []
    run_agent("research", lambda e: None, config=cfg, sandbox=sb, client=client, history=[],
              confirm=lambda c, r: asked.append(r) or True)
    assert len(asked) == 1 and "untrusted web content" in asked[0]   # auto-approve did not answer it


def test_loop_writes_turn_start_to_audit(env, tmp_path):
    from backend.agent.permissions import AuditLog
    import json
    sb, cfg, tp = env
    sb.audit = AuditLog(tp / "logs")
    run_agent("hello there", lambda e: None, config=cfg, sandbox=sb, client=FakeClient(["hi"]), history=[])
    lines = [json.loads(l) for f in (tp / "logs").glob("*.jsonl") for l in f.read_text().splitlines()]
    assert lines[0]["event"] == "turn_start" and lines[0]["message"] == "hello there"
