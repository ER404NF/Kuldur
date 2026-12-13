"""M0 benchmark: tokens/sec, load time and VRAM use per model and context size,
plus a tool-calling check. Run: python scripts/m0_bench.py
Uses only the stdlib so it works before the venv exists."""
import json
import subprocess
import sys
import time
import urllib.request

HOST = "http://localhost:11434"
MODELS = {
    "agent": "huihui_ai/qwen3-abliterated:8b",
    "coder": "qwen2.5-coder:14b",
}
CTX_SIZES = [4096, 8192, 16384]
PROMPT = "Explain how a hash map works in about 200 words."

TOOLS = [{
    "type": "function",
    "function": {
        "name": "run_command",
        "description": "Run a shell command and return its output.",
        "parameters": {
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"],
        },
    },
}]


def post(path, body, timeout=600):
    req = urllib.request.Request(
        HOST + path, json.dumps(body).encode(), {"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


def vram_mib():
    out = subprocess.run(
        ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
        capture_output=True, text=True,
    ).stdout.strip()
    return int(out.splitlines()[0])


def unload(model):
    post("/api/generate", {"model": model, "keep_alive": 0})
    time.sleep(2)


def bench(model, ctx):
    unload(model)
    base = vram_mib()
    r = post("/api/chat", {
        "model": model,
        "messages": [{"role": "user", "content": PROMPT}],
        "stream": False,
        "think": False,
        "options": {"num_ctx": ctx, "num_predict": 300},
    })
    used = vram_mib() - base
    gen_tps = r["eval_count"] / (r["eval_duration"] / 1e9)
    load_s = r.get("load_duration", 0) / 1e9
    # how much of the model landed on GPU, from `ollama ps`
    ps = subprocess.run(["ollama", "ps"], capture_output=True, text=True).stdout
    return {"ctx": ctx, "tok_s": round(gen_tps, 1), "load_s": round(load_s, 1),
            "vram_mib": used, "ps": ps.strip().splitlines()[-1] if ps else ""}


def tool_test(model, tries=5):
    ok = 0
    for _ in range(tries):
        r = post("/api/chat", {
            "model": model,
            "messages": [{"role": "user",
                          "content": "List the files in the current folder using the tool."}],
            "tools": TOOLS,
            "stream": False,
            "think": False,
            "options": {"num_ctx": 8192, "temperature": 0.2},
        })
        calls = r["message"].get("tool_calls") or []
        if calls and calls[0]["function"]["name"] == "run_command" \
                and "command" in calls[0]["function"]["arguments"]:
            ok += 1
    return ok, tries


if __name__ == "__main__":
    results = {}
    for role, model in MODELS.items():
        print(f"\n== {role}: {model}")
        results[role] = {"bench": [], "tools": None}
        for ctx in CTX_SIZES:
            try:
                b = bench(model, ctx)
            except Exception as e:  # e.g. OOM at large ctx
                print(f"  ctx {ctx}: FAILED {e}")
                continue
            results[role]["bench"].append(b)
            print(f"  ctx {b['ctx']:>5}: {b['tok_s']:>5} tok/s  load {b['load_s']}s  "
                  f"+{b['vram_mib']} MiB VRAM")
            print(f"           {b['ps']}")
        ok, n = tool_test(model)
        results[role]["tools"] = f"{ok}/{n}"
        print(f"  tool-calling: {ok}/{n} valid calls")
        unload(model)
    json.dump(results, open("scripts/m0_results.json", "w"), indent=2)
    print("\nWrote scripts/m0_results.json")
