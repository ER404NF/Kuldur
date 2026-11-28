"""Benchmark a single model: tok/s, load time, VRAM, free RAM, CPU/GPU split, tool-calling.
Usage: python scripts/m0_bench_one.py <model> [ctx ...]"""
import json, subprocess, sys, time, urllib.request
sys.path.insert(0, "scripts")
from m0_bench import post, vram_mib, unload, tool_test, PROMPT

def free_ram_gb():
    import ctypes
    class MS(ctypes.Structure):
        _fields_ = [("l", ctypes.c_ulong), ("load", ctypes.c_ulong)] +                    [(n, ctypes.c_ulonglong) for n in ("tp", "ap", "tpf", "apf", "tv", "av", "ae")]
    m = MS(); m.l = ctypes.sizeof(m); ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m))
    return round(m.ap / 2**30, 1)

model = sys.argv[1]; ctxs = [int(c) for c in sys.argv[2:]] or [4096, 8192]
unload(model)
for ctx in ctxs:
    unload(model); ram0 = free_ram_gb(); v0 = vram_mib()
    t = time.time()
    r = post("/api/chat", {"model": model, "messages": [{"role": "user", "content": PROMPT}],
                           "stream": False, "think": False,
                           "options": {"num_ctx": ctx, "num_predict": 300}}, timeout=1800)
    ps = subprocess.run(["ollama", "ps"], capture_output=True, text=True).stdout.strip().splitlines()[-1]
    print(f"ctx {ctx}: {r['eval_count']/(r['eval_duration']/1e9):.1f} tok/s gen, "
          f"{r['prompt_eval_count']/(r['prompt_eval_duration']/1e9):.0f} tok/s prompt, "
          f"load {r.get('load_duration',0)/1e9:.0f}s, wall {time.time()-t:.0f}s, "
          f"+{vram_mib()-v0} MiB VRAM, free RAM {ram0}->{free_ram_gb()} GB")
    print("   ", ps, flush=True)
ok, n = tool_test(model); print(f"tool-calling: {ok}/{n}")
unload(model)
