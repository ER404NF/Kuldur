# Running the model on the Mac mini (planned, not yet tried)

Decided 2026-12-13: host the model on the Mac mini M4 (16 GB) so the laptop stays
usable. Kuldur itself stays on the laptop. The Mac will also run the Fury server and
a proxy.

## Test first

Keep at least 25 GB of disk free. In the Mac's Terminal (needs Homebrew):

```text
brew install llama.cpp
```

```text
llama-server -hf mradermacher/Huihui-Qwen3-Coder-30B-A3B-Instruct-abliterated-i1-GGUF:Q4_K_M -ngl 0 -t 4 -c 8192 -np 1 --cache-ram 0 --jinja --host 127.0.0.1 --port 8080
```

The first run downloads about 18.7 GB. Open `http://127.0.0.1:8080`, ask for a small
function, then ask a second question. Note the tokens per second for both. Press
Ctrl+C if the Mac freezes or gets very sluggish.

Expected speed is 2-6 tokens/s. That is an estimate; nothing has been measured.

## After the test

1. Point Kuldur at it: see "Model backend" in `docs/HANDOFF.md`. The llama.cpp client
   exists but has not been run against a real `llama-server`.
2. Serve on the home network with `--host 0.0.0.0 --api-key <long random key>`.
3. Re-run the coding and tool-call checks from `docs/BENCHMARKS.md`.
4. Start the Fury server and proxy, then measure again with both running.
