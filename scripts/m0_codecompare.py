"""Head-to-head coding comparison. Each task has hidden asserts; code is run in a
subprocess. Usage: python scripts/m0_codecompare.py  -> scripts/m0_codecompare.json"""
import json, re, subprocess, sys, tempfile, os, time, urllib.request

CONTENDERS = [  # (label, model, think, ctx, num_predict)
    ("coder7B",  "qwen2.5-coder:7b",               None,  8192, 900),
    ("agent8B",  "huihui_ai/qwen3-abliterated:8b", False, 8192, 900),
    ("agent8B+think", "huihui_ai/qwen3-abliterated:8b", True, 8192, 4000),
    ("coder14B", "qwen2.5-coder:14b",              None,  4096, 900),
]
if len(sys.argv) > 1:  # run only the named model, e.g. m0_codecompare.py <label> <model> <ctx>
    CONTENDERS = [(sys.argv[1], sys.argv[2], None, int(sys.argv[3]), 900)]
    OUT = f"scripts/m0_codecompare_{sys.argv[1]}.json"
else:
    OUT = "scripts/m0_codecompare.json"
SUFFIX = " Return only one python code block, no explanation, no example usage."
TASKS = {
"lru_cache": ("Implement class `LRUCache` with __init__(capacity), get(key)->value or -1, put(key,value) evicting the least recently used key when over capacity. get and put both count as use.",
"""c=LRUCache(2); c.put(1,1); c.put(2,2); assert c.get(1)==1; c.put(3,3); assert c.get(2)==-1
c.put(4,4); assert c.get(1)==-1 and c.get(3)==3 and c.get(4)==4
c=LRUCache(1); c.put(1,1); c.put(1,5); assert c.get(1)==5; c.put(2,2); assert c.get(1)==-1"""),
"expr_eval": ("Write `evaluate(expr: str) -> float` that evaluates arithmetic with + - * / , parentheses, decimals, spaces and unary minus, with correct precedence. Do NOT use eval/exec/ast.",
"""assert evaluate('1+2*3')==7
assert evaluate('(1+2)*3')==9
assert evaluate('-2*-(3+1)')==8
assert evaluate('10/4-1')==1.5
assert evaluate(' 2 * (3 + 4) * 5 - 6 / 3 ')==68
assert evaluate('--3')==3"""),
"dijkstra": ("Write `shortest_path(graph, start, end)` where graph is {node: {neighbor: weight}} with non-negative weights. Return (distance, path_list), or (float('inf'), []) if unreachable.",
"""g={'A':{'B':1,'C':4},'B':{'C':2,'D':5},'C':{'D':1},'D':{}}
assert shortest_path(g,'A','D')==(4,['A','B','C','D'])
assert shortest_path(g,'D','A')==(float('inf'),[])
assert shortest_path(g,'A','A')==(0,['A'])
g2={'S':{'T':3},'T':{}, 'X':{}}
assert shortest_path(g2,'S','X')==(float('inf'),[])"""),
"toposort": ("Write `topo_sort(deps)` where deps is {task: [prerequisite tasks]}. Return a list with every task (including tasks appearing only as prerequisites) such that prerequisites come first. Raise ValueError if there is a cycle. Break ties alphabetically so the output is deterministic.",
"""assert topo_sort({'a':['b','c'],'b':['c'],'c':[]})==['c','b','a']
assert topo_sort({'x':['y']})==['y','x']
assert topo_sort({'b':[],'a':[]})==['a','b']
try:
    topo_sort({'a':['b'],'b':['a']}); assert False
except ValueError: pass
try:
    topo_sort({'a':['a']}); assert False
except ValueError: pass"""),
"fix_bug": ("This function should return the index of target in a sorted list or -1, but it has bugs (fails on some inputs / can loop forever). Fix it and return the full corrected function.\n```python\ndef bsearch(a, target):\n    lo, hi = 0, len(a)\n    while lo < hi:\n        mid = (lo + hi) // 2\n        if a[mid] == target:\n            return mid\n        elif a[mid] < target:\n            lo = mid\n        else:\n            hi = mid - 1\n    return -1\n```",
"""assert bsearch([],1)==-1
assert [bsearch([1,3,5,7,9],x) for x in [1,3,5,7,9]]==[0,1,2,3,4]
assert bsearch([1,3,5,7,9],4)==-1 and bsearch([1,3,5,7,9],10)==-1 and bsearch([1,3,5,7,9],0)==-1
assert bsearch([2],2)==0 and bsearch([2],3)==-1"""),
"wordwrap": ("Write `wrap(text, width)` that greedily word-wraps text into lines of at most `width` characters, splitting on whitespace, returning a list of lines. A single word longer than width goes on its own line unbroken. Return [] for empty text.",
"""assert wrap('the quick brown fox',10)==['the quick','brown fox']
assert wrap('a bb ccc',3)==['a','bb','ccc']
assert wrap('supercalifragilistic is long',8)==['supercalifragilistic','is long']
assert wrap('',5)==[]
assert wrap('  hello   world ',20)==['hello world']"""),
}

def chat(model, msg, think, ctx, n):
    b = {"model": model, "messages": [{"role": "user", "content": msg}], "stream": False,
         "options": {"num_ctx": ctx, "num_predict": n, "temperature": 0.2}}
    if think is not None: b["think"] = think
    t = time.time()
    r = json.loads(urllib.request.urlopen(urllib.request.Request(
        "http://localhost:11434/api/chat", json.dumps(b).encode(),
        {"Content-Type": "application/json"}), timeout=1800).read())
    return r["message"].get("content", ""), time.time() - t, r.get("eval_count", 0)

def grade(txt, tests):
    m = re.findall(r"```(?:python)?\n(.*?)```", txt, re.S)
    if not m: return False, "no code block"
    code = m[0]
    f = tempfile.NamedTemporaryFile("w", suffix=".py", delete=False, encoding="utf-8")
    f.write(code + "\n\n" + tests + "\nprint('PASS')"); f.close()
    try:
        p = subprocess.run([sys.executable, "-I", f.name], capture_output=True, text=True, timeout=15)
        out = (p.stdout + p.stderr).strip().splitlines()
        return out[-1:] == ["PASS"], (out[-1] if out else "")[:120]
    except subprocess.TimeoutExpired:
        return False, "timeout (infinite loop?)"
    finally:
        os.unlink(f.name)

if __name__ == "__main__":
    res = {}
    for label, model, think, ctx, n in CONTENDERS:
        res[label] = {}
        for name, (prompt, tests) in TASKS.items():
            txt, secs, toks = chat(model, prompt + SUFFIX, think, ctx, n)
            ok, note = grade(txt, tests)
            res[label][name] = {"pass": ok, "secs": round(secs), "tokens": toks, "note": note}
            print(f"{label:14} {name:10} {'PASS' if ok else 'FAIL'} {secs:5.0f}s {toks:5}tok  {'' if ok else note}", flush=True)
        json.dump(res, open(OUT, "w"), indent=2)
    print("\nSUMMARY")
    for label, r in res.items():
        p = sum(v["pass"] for v in r.values()); t = sum(v["secs"] for v in r.values())
        print(f"{label:14} {p}/{len(r)} passed, {t}s total")
